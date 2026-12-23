//! 右侧详情：预览、文件内查找、信息和外部打开。

use crate::{
    actions::*,
    assets::file_icon,
    find,
    kind::{Kind, Opener},
    load::{self, Content, ENCODINGS, Options, SMALL_TEXT, TextDoc},
    memory,
    picture::{Picture, Zoom},
    store::Store,
    table_view::Sheet,
    theme::{bold, colors, note},
    trace,
    widgets::{Probe as _, blank, button, focus_ring, tab, tool},
};
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, CursorStyle, Entity, EntityId, EventEmitter, FocusHandle, Focusable as _,
    ImageCacheError, ImageSource, ImgResourceLoader, KeyContext, ListOffset, MouseButton, MouseDownEvent,
    MouseMoveEvent, Pixels, Point, RenderImage, Resource, Role, ScrollEvent, SharedString, SharedUri, Subscription,
    Task, Window, canvas,
    component::{
        Icon, Sizable as _, Theme,
        highlighter::HighlightTheme,
        input::{Editor, EditorState, Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
        table::{DataTable, TableState},
        text::{RangeHighlight, TextView, TextViewState, TextViewStyle},
    },
    div,
    prelude::*,
    px, relative, rems,
};
use satchel_core::FileInfo;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    io::Read as _,
    ops::Range,
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

/// 方向键一次滚动多少。
const LINE: Pixels = px(40.);
/// 文档里的图片超过这么多像素（约占 64 MB）或边长就不显示：组件会整张解码、整张放进一张纹理。
const INLINE_PIXELS: u64 = 16 << 20;
const INLINE_SIDE: u32 = 8192;
/// 正文超过这个大小时，换行排版要停顿 1 秒以上（每 MB 约 2 秒，组件库只能在界面线程做）：
/// 打开前先告诉用户；窗口变宽窄或文件更新会触发重排，这时直接关掉。
const SLOW_WRAP: usize = 400 * 1024;
const WRAPPING: &str = "内容较大，正在排版，界面会停顿几秒到十几秒……";
const WRAP_CLOSED: &str = "内容较大，窗口宽度或文件变了以后要重新排版，已先关闭自动换行。需要时再打开。";

const WRAP_GONE: &str = "内容太大，已关闭自动换行。";

pub enum PreviewEvent {
    /// 窄窗口里返回列表。
    Back,
}

enum View {
    Loading,
    Text(Entity<EditorState>),
    Markdown(MarkdownView),
    Table(Entity<TableState<Sheet>>),
    Picture(Rc<RefCell<Picture>>),
    Unavailable(String),
    Failed(String),
}

type Images = Arc<Mutex<BTreeMap<Arc<Path>, Inline>>>;

/// 文档里用到的一张图片。
struct Inline {
    /// 修改时间和大小，变了就要重新读。
    stamp: (SystemTime, u64),
    /// 太大，不在文档里显示。
    huge: bool,
}

struct MarkdownView {
    state: Entity<TextViewState>,
    text: Arc<str>,
    /// 查找结果是按哪一份内容算的。
    searched: Option<Arc<str>>,
    /// 内容更新后，等解析完再回到原来的位置。
    restore: Option<ListOffset>,
    /// 显示过的内嵌图片，离开时要释放。
    images: Images,
    _parsed: Subscription,
}

/// 查找结果。文本由编辑器自己记着。
#[derive(Default)]
enum Found {
    #[default]
    Nothing,
    Ranges(Vec<Range<usize>>),
    Cells(Vec<u32>),
}

pub struct Preview {
    store: Store,
    file: Option<FileInfo>,
    /// 存放路径，用来判断文档引用的图片在不在同一个项目里。
    root: Arc<Path>,
    open_with: BTreeMap<String, String>,
    options: Options,
    /// 用户手动选的；没选过时按大小决定。
    wrap: Option<bool>,
    wrap_note: Option<&'static str>,
    /// 用户刚点开了换行，等着按现在的内容排一遍。
    wrap_asked: bool,
    /// 大文本开着自动换行时的窗口宽度。
    wrapped_at: Option<Pixels>,
    show_info: bool,
    copied: bool,
    view: View,
    encoding: &'static str,
    /// 认不出编码，要让用户能自己选。
    undecided: bool,
    text_len: usize,
    notes: Vec<String>,
    /// 外部打开失败等，显示到换文件为止。
    problem: Option<String>,
    /// 换文件、换编码都加一，旧的读取结果据此丢弃。
    generation: u64,
    finding: bool,
    query: Entity<InputState>,
    found: Found,
    current: usize,
    /// 窄窗口里只显示详情，要有“返回”。
    pub alone: bool,
    body: FocusHandle,
    drag: Option<Point<Pixels>>,
    _load: Task<()>,
    _find: Task<()>,
    _query: Subscription,
}

impl EventEmitter<PreviewEvent> for Preview {}

impl Preview {
    pub fn new(store: Store, window: &mut Window, cx: &mut Context<Self>) -> Preview {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("在文件里查找"));
        let on_query = cx.subscribe_in(&query, window, |this, _, event, _, cx| match event {
            InputEvent::Change => this.search(true, cx),
            InputEvent::PressEnter { shift, .. } => this.step(!shift, cx),
            _ => {}
        });
        Preview {
            store,
            file: None,
            root: Path::new("").into(),
            open_with: BTreeMap::new(),
            options: Options::default(),
            wrap: None,
            wrap_note: None,
            wrap_asked: false,
            wrapped_at: None,
            show_info: false,
            copied: false,
            view: View::Loading,
            encoding: "",
            undecided: false,
            text_len: 0,
            notes: Vec::new(),
            problem: None,
            generation: 0,
            finding: false,
            query,
            found: Found::Nothing,
            current: 0,
            alone: false,
            body: cx.focus_handle().tab_stop(true),
            drag: None,
            _load: Task::ready(()),
            _find: Task::ready(()),
            _query: on_query,
        }
    }

    pub fn configure(&mut self, root: &Path, open_with: BTreeMap<String, String>, cx: &mut Context<Self>) {
        if self.open_with != open_with || *self.root != *root {
            (self.root, self.open_with) = (root.into(), open_with);
            cx.notify();
        }
    }

    pub fn file(&self) -> Option<&FileInfo> {
        self.file.as_ref()
    }

    /// 显示一个文件。还是同一个文件时，只在内容或位置变了才重新读，并保留滚动位置。
    pub fn show(&mut self, file: Option<FileInfo>, window: &mut Window, cx: &mut Context<Self>) {
        let same = match (&self.file, &file) {
            (Some(old), Some(new)) => old.id == new.id,
            (None, None) => return,
            _ => false,
        };
        let changed = match (&self.file, &file) {
            (Some(old), Some(new)) => old.revision != new.revision || old.path != new.path || old.name != new.name,
            _ => true,
        };
        let hurried = self.file.is_some() && matches!(self.view, View::Loading);
        self.file = file;
        cx.notify();
        if same {
            if changed || matches!(self.view, View::Failed(_)) {
                self.load(true, window, cx);
            }
            return;
        }
        // 旧内容必须立刻撤下，不能等新内容读完。
        self.clear(window, cx);
        self.options = Options::default();
        self.wrap = None;
        self.wrap_note = None;
        self.wrap_asked = false;
        self.wrapped_at = None;
        self.problem = None;
        self.copied = false;
        self.show_info = false;
        if self.file.is_some() {
            self.load_after(if hurried { Duration::from_millis(80) } else { Duration::ZERO }, false, window, cx);
        }
    }

    /// 从搜索结果打开：在文件里接着找这个词。
    pub fn find_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.finding = true;
        let text = text.to_owned();
        self.query.update(cx, |q, cx| q.set_value(text, window, cx));
        self.search(true, cx);
        cx.notify();
    }

    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.finding {
            return false;
        }
        self.finding = false;
        self.found = Found::Nothing;
        self._find = Task::ready(());
        match &self.view {
            View::Text(editor) => editor.update(cx, |e, cx| e.close_search(cx)),
            View::Markdown(md) => md.state.update(cx, |s, cx| s.clear_range_highlights(cx)),
            View::Table(table) => table.update(cx, |t, cx| {
                (t.delegate_mut().query, t.delegate_mut().current) = (String::new(), None);
                cx.notify();
            }),
            _ => {}
        }
        self.focus_body(window, cx);
        cx.notify();
        true
    }

    pub fn focus_body(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_target(cx), cx);
    }

    /// 编辑器和表格自己接收焦点，其余的由外层接。
    fn focus_target(&self, cx: &App) -> FocusHandle {
        match &self.view {
            View::Text(editor) if !self.show_info => editor.focus_handle(cx),
            View::Table(table) if !self.show_info => table.focus_handle(cx),
            _ => self.body.clone(),
        }
    }

    pub fn open_external(&mut self, cx: &mut Context<Self>) {
        if let Some(file) = &self.file {
            self.problem = Opener::of(&file.name, &self.open_with).run(&file.path).err();
            cx.notify();
        }
    }

    // ---- 载入 ----

    /// 撤下现在的内容。图片要从显存移除。
    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.view, View::Loading);
        self.release(old, window, cx);
        self.found = Found::Nothing;
        self.current = 0;
        self.notes.clear();
        self.encoding = "";
        self.undecided = false;
        self.text_len = 0;
        self.drag = None;
        self.generation += 1;
        self._load = Task::ready(());
        self._find = Task::ready(());
    }

    fn load(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.load_after(Duration::ZERO, keep, window, cx);
    }

    /// `keep` 表示还是这个文件：读完之前继续显示现在的内容，读完后回到原来的位置。
    ///
    /// 按住方向键连续切换时先等一下再读，免得每个经过的大文件都读一遍。
    fn load_after(&mut self, wait: Duration, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file.clone() else { return };
        self.generation += 1;
        let generation = self.generation;
        let (store, options) = (self.store.clone(), self.options.clone());
        trace::started(&file.name);
        self._load = cx.spawn_in(window, async move |this, cx| {
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            let work = async move { store.open_file(&file).and_then(|opened| load::load(&file, opened, &options)) };
            let result = cx.background_executor().spawn(work).await;
            _ = this.update_in(cx, |this, window, cx| {
                // 任务被替换时通常已经取消，这里再核对一次。
                if this.generation == generation {
                    this.loaded(result, keep, window, cx);
                }
            });
        });
        cx.notify();
    }

    fn loaded(&mut self, result: Result<Content, String>, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.generation;
        let focused = self.focus_target(cx).contains_focused(window, cx);
        self.wrap_note = self.wrap_note.filter(|note| *note != WRAPPING);
        let old = std::mem::replace(&mut self.view, View::Loading);
        self.view = match (result, old) {
            (Err(e), old) => {
                self.release(old, window, cx);
                View::Failed(e)
            }
            (Ok(content), old) => self.build(content, old, keep, window, cx),
        };
        self.generation = generation;
        self.wrap_asked = false;
        trace::ready(&self.notes);
        // 内容换了一种控件时，焦点跟过去，不然键盘就没反应了。
        if focused {
            self.focus_body(window, cx);
        }
        if let View::Markdown(md) = &self.view {
            // 很小的文档建好时就解析完了，不会再有通知。
            self.markdown_changed(md.state.clone(), cx);
        } else if self.finding {
            self.search(!keep, cx);
        }
        cx.notify();
    }

    /// 旧内容交到这里就算用完了。GPUI 不会自己释放图片：解码结果留在资源缓存里，纹理留在显存里。
    fn release(&self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        match view {
            View::Picture(picture) => picture.borrow_mut().release(window),
            View::Markdown(md) => {
                let images = std::mem::take(&mut *md.images.lock().unwrap());
                for (path, _) in images.into_iter().filter(|(_, image)| !image.huge) {
                    drop_inline(path, window, cx);
                }
            }
            View::Text(_) | View::Table(_) => {}
            View::Loading | View::Unavailable(_) | View::Failed(_) => return,
        }
        memory::give_back_soon(cx);
    }

    fn build(&mut self, content: Content, old: View, keep: bool, window: &mut Window, cx: &mut Context<Self>) -> View {
        self.notes.clear();
        self.encoding = "";
        self.undecided = false;
        self.text_len = 0;
        match content {
            Content::Text(doc) => {
                let offset = match &old {
                    View::Text(editor) if keep => Some(editor.read(cx).scroll_offset()),
                    _ => None,
                };
                self.release(old, window, cx);
                self.describe(&doc);
                let slow = self.text_len > SLOW_WRAP;
                // 只有刚点开的那一次才排；文件更新后（包括从小变大）都不能自己停顿几十秒。
                let agreed = self.wrap_asked && self.can_wrap();
                if slow && self.wraps() && !agreed {
                    self.wrap = Some(false);
                    self.wrap_note = Some(if self.can_wrap() { WRAP_CLOSED } else { WRAP_GONE });
                }
                let wrap = self.wraps();
                self.wrapped_at = (wrap && slow).then(|| window.viewport_size().width);
                let whole = doc.omitted == 0;
                let editor = cx.new(|cx| {
                    let mut state = EditorState::new(window, cx)
                        .language(doc.language)
                        // 只读了首尾时，后半部分的行号是错的。
                        .line_number(whole)
                        .soft_wrap(wrap)
                        .searchable(false)
                        .replaceable(false);
                    state.set_value(doc.text, window, cx);
                    if let Some(mut offset) = offset {
                        if wrap {
                            offset.x = px(0.);
                        }
                        state.set_scroll_offset(offset, cx);
                    }
                    state
                });
                View::Text(editor)
            }
            Content::Markdown(doc) => {
                self.describe(&doc);
                let text: Arc<str> = doc.text.into();
                let (state, images, restore) = match old {
                    View::Markdown(old) if keep => {
                        let top = old.state.read(cx).list_state().logical_scroll_top();
                        old.state.update(cx, |s, cx| s.set_text(&text, cx));
                        // 新内容不一定还引用它们，说明要重新算。
                        old.images.lock().unwrap().retain(|_, image| !image.huge);
                        (old.state, old.images, Some(top))
                    }
                    old => {
                        self.release(old, window, cx);
                        let new =
                            |cx: &mut Context<_>| TextViewState::markdown(&text, cx).scrollable(true).selectable(true);
                        (cx.new(new), Images::default(), None)
                    }
                };
                let _parsed = cx.observe(&state, Self::markdown_changed);
                View::Markdown(MarkdownView { state, text, searched: None, restore, images, _parsed })
            }
            Content::Table(data) => {
                self.encoding = data.encoding;
                self.notes.extend(load::lossy_note(data.lossy, data.encoding));
                let data = Arc::new(data);
                match old {
                    View::Table(table) if keep => {
                        table.update(cx, |t, cx| {
                            *t.delegate_mut() = Sheet::new(data);
                            t.refresh(cx);
                            cx.notify();
                        });
                        View::Table(table)
                    }
                    old => {
                        self.release(old, window, cx);
                        View::Table(
                            cx.new(|cx| {
                                TableState::new(Sheet::new(data), window, cx).col_movable(false).sortable(false)
                            }),
                        )
                    }
                }
            }
            Content::Picture(mut picture) => {
                if let (View::Picture(old), true) = (&old, keep) {
                    picture.adopt(&old.borrow());
                }
                self.release(old, window, cx);
                View::Picture(Rc::new(RefCell::new(picture)))
            }
            Content::Unavailable(reason) => {
                self.release(old, window, cx);
                View::Unavailable(reason)
            }
            Content::NotText => {
                self.release(old, window, cx);
                self.undecided = true;
                View::Unavailable("内容不像文本。如果它是文本，可以在上面选一种编码。".into())
            }
        }
    }

    fn describe(&mut self, doc: &TextDoc) {
        self.encoding = doc.encoding;
        self.text_len = doc.text.len();
        self.notes = doc.notes();
    }

    pub fn wraps(&self) -> bool {
        self.wrap.unwrap_or(self.text_len <= SMALL_TEXT)
    }

    /// 每 MB 要排约 2 秒，太大的内容一点就会卡住几十秒，不提供。
    fn can_wrap(&self) -> bool {
        self.text_len <= load::TEXT_LIMIT as usize
    }

    fn toggle_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on = !self.wraps();
        self.wrap = Some(on);
        self.wrap_asked = on;
        self.wrap_note = None;
        self.wrapped_at = None;
        let View::Text(editor) = &self.view else { return };
        if on {
            // 组件库的 `set_soft_wrap(true)` 会按两种宽度各排一遍；重建编辑器只排一遍。
            // 排版只能在界面线程做，大文本先留出几帧把说明画出来。
            let slow = self.text_len > SLOW_WRAP;
            self.wrap_note = slow.then_some(WRAPPING);
            self.load_after(if slow { Duration::from_millis(100) } else { Duration::ZERO }, true, window, cx);
        } else {
            editor.clone().update(cx, |e, cx| e.set_soft_wrap(false, window, cx));
        }
        cx.notify();
    }

    /// 大文本开着自动换行时，窗口每变一次宽度都要重排一遍；在排版之前关掉。
    fn drop_slow_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wrapped_at.is_none_or(|width| width == window.viewport_size().width) {
            return;
        }
        self.wrapped_at = None;
        self.wrap = Some(false);
        self.wrap_note = Some(WRAP_CLOSED);
        if let View::Text(editor) = &self.view {
            editor.clone().update(cx, |e, cx| e.set_soft_wrap(false, window, cx));
        }
    }

    pub fn set_encoding(&mut self, encoding: Option<&'static str>, window: &mut Window, cx: &mut Context<Self>) {
        self.options.encoding = encoding;
        self.load(true, window, cx);
    }

    fn toggle_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.options.source = !self.options.source;
        self.load(false, window, cx);
    }

    fn markdown_changed(&mut self, _: Entity<TextViewState>, cx: &mut Context<Self>) {
        let View::Markdown(md) = &mut self.view else { return };
        // 解析在后台进行，落地的可能还是上一份。
        if md.state.read(cx).rendered_text().source() != &*md.text {
            return;
        }
        if let Some(top) = md.restore.take() {
            md.state.read(cx).list_state().scroll_to(top);
        }
        // 高亮跟着文字走，但新内容里的匹配要重新算。
        let stale = md.searched.as_ref().is_none_or(|text| !Arc::ptr_eq(text, &md.text));
        if self.finding && stale {
            self.search(false, cx);
        }
    }

    /// 现在显示的文字，还没读完时为空。
    #[cfg(test)]
    pub fn shown(&self, cx: &App) -> Option<String> {
        match &self.view {
            View::Text(editor) => Some(editor.read(cx).value().to_string()),
            View::Markdown(md) => Some(md.state.read(cx).rendered_text().as_str().to_owned()),
            View::Table(table) => Some(table.read(cx).delegate().data.cell(1, 0).to_owned()),
            View::Unavailable(reason) | View::Failed(reason) => Some(reason.clone()),
            View::Picture(_) => Some("图片".into()),
            View::Loading => None,
        }
    }

    #[cfg(test)]
    pub fn editor(&self) -> Option<Entity<EditorState>> {
        if let View::Text(editor) = &self.view { Some(editor.clone()) } else { None }
    }

    /// 文档里放行的图片。
    #[cfg(test)]
    pub fn images(&self) -> Vec<std::path::PathBuf> {
        let View::Markdown(md) = &self.view else { return Vec::new() };
        let images = md.images.lock().unwrap();
        images.iter().filter(|(_, image)| !image.huge).map(|(path, _)| path.to_path_buf()).collect()
    }

    /// 文档里这张图现在显示的宽度，单位是图片像素；还没读完时为空。
    #[cfg(test)]
    pub fn inline_width(&self, path: &Path, cx: &mut App) -> Option<i32> {
        let View::Markdown(md) = &self.view else { return None };
        if !md.images.lock().unwrap().contains_key(path) {
            return None;
        }
        let image = cx.fetch_asset::<ImgResourceLoader>(&Resource::Path(path.into()))?.ok()?;
        Some(image.size(0).width.0)
    }

    // ---- 查找 ----

    fn searchable(&self) -> bool {
        !self.show_info && matches!(self.view, View::Text(_) | View::Markdown(_) | View::Table(_) | View::Loading)
    }

    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.file.is_none() || !self.searchable() {
            return;
        }
        self.finding = true;
        self.query.update(cx, |q, cx| {
            q.focus(window, cx);
            q.select_all(window, cx);
        });
        self.search(true, cx);
        cx.notify();
    }

    /// 重新查找。`reveal` 表示滚动到当前这一处。
    fn search(&mut self, reveal: bool, cx: &mut Context<Self>) {
        if !self.finding {
            return;
        }
        let query = self.query.read(cx).value();
        self._find = Task::ready(());
        self.current = 0;
        match &mut self.view {
            View::Text(editor) => editor.update(cx, |e, cx| {
                // 只有 ASCII 不分大小写，与 `find::matches` 一致。
                e.set_search_query(query.to_string(), true, cx);
                if reveal {
                    // 没有“滚动到当前处”的接口，走一步再退回来。
                    e.next_search_match(cx);
                    e.previous_search_match(cx);
                    settle_sideways(false, cx);
                }
            }),
            View::Markdown(md) => {
                let rendered = md.state.read(cx).rendered_text();
                let found = find::matches(rendered.as_str().as_bytes(), query.as_bytes());
                self.found = Found::Ranges(found.map(|at| at..at + query.len()).collect());
                // 新内容还没解析完时，这次算的是旧内容，解析完要再来一次。
                md.searched = (rendered.source() == &*md.text).then(|| md.text.clone());
                self.mark_current(reveal, cx);
            }
            View::Table(table) => {
                let data = table.read(cx).delegate().data.clone();
                let query = query.to_string();
                self.found = Found::Nothing;
                self._find = cx.spawn(async move |this, cx| {
                    let text = query.clone();
                    let search = async move { data.find(&text) };
                    let cells = cx.background_executor().spawn(search).await;
                    _ = this.update(cx, |this, cx| {
                        this.found = Found::Cells(cells);
                        if let View::Table(table) = &this.view {
                            table.update(cx, |t, _| t.delegate_mut().query = query);
                        }
                        this.mark_current(reveal, cx);
                    });
                });
            }
            _ => {}
        }
        cx.notify();
    }

    fn mark_current(&mut self, reveal: bool, cx: &mut Context<Self>) {
        let c = colors(cx);
        match (&self.view, &self.found) {
            (View::Markdown(md), Found::Ranges(ranges)) => {
                let current = self.current;
                let highlights = ranges
                    .iter()
                    .enumerate()
                    .map(|(i, r)| RangeHighlight::new(r.clone(), if i == current { c.current_mark } else { c.mark }));
                let highlights: Vec<_> = highlights.collect();
                let target = ranges.get(current).filter(|_| reveal).cloned();
                md.state.update(cx, |state, cx| {
                    // 内容刚好又变了时会被拒绝，解析完还会再来一次。
                    _ = state.set_range_highlights(highlights, cx);
                    if let Some(target) = target {
                        _ = state.reveal_range(target, cx);
                    }
                });
            }
            (View::Table(table), Found::Cells(cells)) => {
                let at = cells.get(self.current).copied();
                table.update(cx, |t, cx| {
                    let cell = at.map(|at| t.delegate().data.locate(at));
                    t.delegate_mut().current = cell;
                    if let Some(cell) = cell.filter(|_| reveal) {
                        // 表头总在最上面，不用滚动。
                        if cell.row > 0 {
                            t.scroll_to_row(cell.row - 1, cx);
                        }
                        t.scroll_to_col(cell.column + 1, cx);
                    }
                    cx.notify();
                });
            }
            _ => {}
        }
        cx.notify();
    }

    pub fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.finding {
            return;
        }
        let total = self.counts(cx).1;
        if let View::Text(editor) = &self.view {
            editor.update(cx, |e, cx| {
                walk(e, forward, cx);
                settle_sideways(forward, cx);
            });
        } else if total > 0 {
            self.current = (self.current + if forward { 1 } else { total - 1 }) % total;
            self.mark_current(true, cx);
        }
        cx.notify();
    }

    /// 当前第几处（从 1 起）和总数。
    fn counts(&self, cx: &App) -> (usize, usize) {
        let total = match (&self.view, &self.found) {
            (View::Text(editor), _) => {
                let matcher = &editor.read(cx).search_session().matcher;
                let total = matcher.len();
                return (if total == 0 { 0 } else { matcher.current_match_index() + 1 }, total);
            }
            (_, Found::Ranges(r)) => r.len(),
            (_, Found::Cells(c)) => c.len(),
            _ => 0,
        };
        (if total == 0 { 0 } else { self.current + 1 }, total)
    }

    // ---- 键盘滚动 ----

    fn scroll(&mut self, by: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        match &self.view {
            View::Markdown(md) => {
                md.state.read(cx).list_state().scroll_by(by);
                md.state.update(cx, |_, cx| cx.notify());
            }
            View::Picture(p) => p.borrow_mut().pan(Point { x: px(0.), y: -by }, window.scale_factor()),
            _ => return,
        }
        cx.notify();
    }

    fn scroll_sideways(&mut self, by: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        if let View::Picture(p) = &self.view {
            p.borrow_mut().pan(Point { x: -by, y: px(0.) }, window.scale_factor());
            cx.notify();
        }
    }

    fn page(&self, cx: &App) -> Pixels {
        match &self.view {
            View::Markdown(md) => md.state.read(cx).bounds().size.height * 0.9,
            View::Picture(p) => p.borrow().page(),
            _ => px(0.),
        }
    }

    // ---- 绘制 ----

    fn header(&self, file: &FileInfo, cx: &mut Context<Self>) -> impl IntoElement {
        let opener = Opener::of(&file.name, &self.open_with);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .px(px(14.))
            .py(px(10.))
            .when(self.alone, |d| {
                d.child(button("back", "返回").on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::Back))))
            })
            .child(
                div()
                    .id("file-title")
                    .test_support()
                    .flex_1()
                    .min_w(px(140.))
                    .text_size(px(18.))
                    .font_weight(bold())
                    .child(SharedString::from(file.name.clone())),
            )
            .child(
                button("open-external", opener.label())
                    .tooltip("Ctrl+O")
                    .on_click(cx.listener(|this, _, _, cx| this.open_external(cx))),
            )
    }

    fn tabs(&self, file: &FileInfo, cx: &mut Context<Self>) -> impl IntoElement {
        let kind = Kind::of(&file.name);
        let shown = !self.show_info;
        let text = shown && matches!(self.view, View::Text(_));
        // 太大的 Markdown 和 CSV 本来就只能看源码。
        let both_ways = match kind {
            Kind::Markdown => file.size <= SMALL_TEXT as u64,
            Kind::Csv => file.size <= load::CSV_LIMIT,
            _ => false,
        };
        let this = cx.entity().downgrade();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(18.))
            .px(px(14.))
            .border_b_1()
            .border_color(colors(cx).line)
            .child(
                tab("tab-preview", "预览", shown, cx)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_info = false;
                        cx.notify();
                    }))
                    .test_support(),
            )
            .child(
                tab("tab-info", "信息", !shown, cx)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_info = true;
                        cx.notify();
                    }))
                    .test_support(),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .ml_auto()
                    .gap(px(4.))
                    .when(shown && (self.undecided || !self.encoding.is_empty()), |d| {
                        let chosen = self.options.encoding;
                        d.child(
                            tool("encoding", if self.undecided { "选择编码" } else { self.encoding }, None)
                                .tooltip("文字编码")
                                .dropdown_caret(true)
                                .dropdown_menu(move |menu, _, _| {
                                    let choices = std::iter::once(None).chain(ENCODINGS.map(Some));
                                    choices.fold(menu, |menu, encoding| {
                                        let this = this.clone();
                                        menu.item(
                                            PopupMenuItem::new(encoding.unwrap_or("自动识别"))
                                                .checked(chosen == encoding)
                                                .on_click(move |_, window, cx| {
                                                    _ = this
                                                        .update(cx, |this, cx| this.set_encoding(encoding, window, cx));
                                                }),
                                        )
                                    })
                                }),
                        )
                    })
                    .when(shown && both_ways && !self.encoding.is_empty(), |d| {
                        d.child(
                            tool("source", "源码", Some(self.options.source))
                                .on_click(cx.listener(|this, _, window, cx| this.toggle_source(window, cx))),
                        )
                    })
                    .when(text && self.can_wrap(), |d| {
                        d.child(
                            tool("wrap", "自动换行", Some(self.wraps()))
                                .on_click(cx.listener(|this, _, window, cx| this.toggle_wrap(window, cx))),
                        )
                    })
                    .when(self.searchable(), |d| {
                        d.child(tool("find", "查找", Some(self.finding)).tooltip("Ctrl+F").on_click(cx.listener(
                            |this, _, window, cx| {
                                if !this.close_find(window, cx) {
                                    this.open_find(window, cx);
                                }
                            },
                        )))
                    }),
            )
    }

    fn find_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let (at, total) = self.counts(cx);
        let empty = self.query.read(cx).value().is_empty();
        let count = if total == 0 && !empty { "没有找到".to_owned() } else { format!("{at} / {total}") };
        div()
            .key_context("FindBar")
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .px(px(14.))
            .py(px(8.))
            .border_b_1()
            .border_color(c.line)
            .bg(c.band)
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.))
                    .max_w(px(300.))
                    .child(Input::new(&self.query).id("find-input").aria_label("在文件里查找").h(px(32.)).bg(c.field)),
            )
            .child(
                note(cx)
                    .id("find-count")
                    .role(Role::Status)
                    .aria_label(count.clone())
                    .test_support()
                    .whitespace_nowrap()
                    .child(count),
            )
            .child(button("find-previous", "上一处").on_click(cx.listener(|this, _, _, cx| this.step(false, cx))))
            .child(button("find-next", "下一处").on_click(cx.listener(|this, _, _, cx| this.step(true, cx))))
            .child(button("find-close", "关闭").on_click(cx.listener(|this, _, window, cx| {
                this.close_find(window, cx);
            })))
    }

    fn strip(&self, cx: &App) -> Option<impl IntoElement> {
        let c = colors(cx);
        let wrapping = self.wrap_note.map(str::to_owned);
        let huge = if let View::Markdown(md) = &self.view { huge_note(&md.images) } else { None };
        let notes: Vec<String> = self.notes.iter().cloned().chain(wrapping).chain(huge).collect();
        if notes.is_empty() && self.problem.is_none() {
            return None;
        }
        let problem = self.problem.clone().map(|p| div().text_color(c.danger).child(p));
        Some(
            div()
                .id("notes")
                .role(Role::Status)
                .aria_label(self.problem.iter().chain(&notes).cloned().collect::<Vec<_>>().join("\n"))
                .test_support()
                .flex_none()
                .px(px(14.))
                .py(px(8.))
                .text_size(px(14.))
                .border_b_1()
                .border_color(c.line)
                .bg(c.band)
                .children(problem)
                .children(notes.into_iter().map(|n| div().child(n))),
        )
    }

    fn content(&self, file: &FileInfo, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match &self.view {
            View::Loading => blank("正在读取……", "", cx).id("loading").test_support().into_any_element(),
            View::Failed(e) => blank("没能读取这个文件", e.clone(), cx).id("failed").test_support().into_any_element(),
            View::Unavailable(reason) => self.unavailable(file, reason, cx).into_any_element(),
            View::Text(editor) => Editor::new(editor)
                .h(relative(1.))
                .bordered(false)
                .readonly(true)
                .aria_label(file.name.clone())
                .into_any_element(),
            View::Markdown(md) => self.markdown(md, file, cx).into_any_element(),
            View::Table(table) => {
                DataTable::new(table).accessibility_label(file.name.clone()).bordered(false).small().into_any_element()
            }
            View::Picture(picture) => self.picture(picture, window, cx).into_any_element(),
        }
    }

    fn markdown(&self, md: &MarkdownView, file: &FileInfo, cx: &Context<Self>) -> impl IntoElement {
        let this = cx.entity_id();
        let c = colors(cx);
        let (root, file) = (self.root.clone(), file.clone());
        let images = md.images.clone();
        let theme = Theme::global(cx);
        let head = {
            let mut s = gpui_kit::StyleRefinement::default();
            s = s.bg(gpui_kit::transparent_black()).text_color(c.muted);
            s
        };
        let style = TextViewStyle {
            heading_base_font_size: px(15.),
            highlight_theme: theme.highlight_theme.clone() as Arc<HighlightTheme>,
            is_dark: c.dark,
            ..TextViewStyle::default()
        }
        .paragraph_gap(rems(0.7))
        .heading_font_size(|level, _| {
            px(match level {
                1 => 22.,
                2 => 17.,
                _ => 15.,
            })
        })
        .table_head(head);
        div().size_full().line_height(relative(1.5)).child(
            TextView::new(&md.state)
                .size_full()
                .scrollable(true)
                .selectable(true)
                .style(style)
                .image_source(move |uri| image_source(&root, &file, uri, &images, this))
                .on_link_click(|url, _, _, cx| {
                    // 文档可能来自别处，只放行网页和邮件链接。
                    if ["http://", "https://", "mailto:"].iter().any(|s| url.starts_with(s)) {
                        cx.open_url(url);
                    }
                })
                .px(px(18.))
                .py(px(16.)),
        )
    }

    fn unavailable(&self, file: &FileInfo, reason: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let opener = Opener::of(&file.name, &self.open_with);
        div()
            .id("unavailable")
            .test_support()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(12.))
            .px(px(18.))
            .py(px(32.))
            .child(Icon::new(file_icon(&file.name)).size(px(44.)).text_color(colors(cx).muted))
            .child(div().font_weight(bold()).child(SharedString::from(file.name.clone())))
            .child(div().text_color(colors(cx).muted).child(format!(
                "{reason}大小 {}，修改于 {}。",
                load::size(file.size),
                when(file.changed_at)
            )))
            .child(button("open-here", opener.label()).on_click(cx.listener(|this, _, _, cx| this.open_external(cx))))
    }

    fn picture(&self, picture: &Rc<RefCell<Picture>>, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let factor = window.scale_factor();
        let (zoom, size, percent) = {
            let p = picture.borrow();
            (p.zoom, format!("{} × {} 像素", p.width, p.height), p.percent(factor))
        };
        let choices = [("适合宽度", Zoom::FitWidth), ("100%", Zoom::Percent(100)), ("200%", Zoom::Percent(200))];
        let buttons = choices.into_iter().enumerate().map(|(i, (label, choice))| {
            let on = zoom == choice;
            button(("zoom", i), label).toggled(on).when(on, |b| b.font_weight(bold()).border_color(c.ink)).on_click(
                cx.listener(move |this, _, window, cx| {
                    if let View::Picture(p) = &this.view {
                        p.borrow_mut().set_zoom(choice, window.scale_factor());
                        cx.notify();
                    }
                }),
            )
        });
        let paint = picture.clone();
        let this = cx.entity_id();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .px(px(14.))
                    .py(px(12.))
                    .children(buttons)
                    .child(note(cx).child(format!("{size}，显示为 {percent}%"))),
            )
            .child(
                div()
                    .id("picture")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .mx(px(14.))
                    .mb(px(14.))
                    .overflow_hidden()
                    .bg(c.band)
                    .cursor(if self.drag.is_some() { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, _, cx| {
                            this.drag = Some(e.position);
                            cx.notify();
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                        if let (Some(from), View::Picture(p)) = (this.drag, &this.view) {
                            if e.pressed_button == Some(MouseButton::Left) {
                                p.borrow_mut().pan(e.position - from, window.scale_factor());
                                this.drag = Some(e.position);
                            } else {
                                this.drag = None;
                            }
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.drag = None;
                            cx.notify();
                        }),
                    )
                    .on_scroll(cx.listener(|this, e: &ScrollEvent, window, cx| {
                        if let View::Picture(p) = &this.view {
                            p.borrow_mut().pan(e.delta.pixel_delta(LINE), window.scale_factor());
                            cx.notify();
                        }
                    }))
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                if paint.borrow_mut().paint(bounds, window) {
                                    window.on_next_frame(move |_, cx| cx.notify(this));
                                }
                            },
                        )
                        .size_full(),
                    ),
            )
    }

    fn info(&self, file: &FileInfo, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let none = || "无".to_owned();
        let rows = [
            ("位置", format!("{} / {} / {}", file.client, file.project, file.task)),
            ("路径", file.path.display().to_string()),
            ("用途", file.usage.map_or_else(|| "没有放在四个用途目录里".into(), |u| u.to_string())),
            ("标签", if file.tags.is_empty() { none() } else { file.tags.join("、") }),
            ("来源", file.source.clone()),
            ("存入时间", when(file.added_at)),
            ("修改时间", format!("{}，{}", when(file.changed_at), file.changed_by)),
            ("大小", load::size(file.size)),
            ("旧版本", if file.keeps_versions { "修改时会保留" } else { "这类文件不保留" }.into()),
        ];
        div()
            .id("info")
            .test_support()
            .size_full()
            .overflow_y_scrollbar()
            .px(px(18.))
            .py(px(12.))
            .children(rows.into_iter().map(|(label, value)| {
                div()
                    .flex()
                    .gap(px(12.))
                    .py(px(7.))
                    .border_b_1()
                    .border_color(c.line)
                    .child(note(cx).w(px(64.)).flex_none().child(label))
                    .child(div().flex_1().min_w_0().child(value))
            }))
            .child(div().flex().pt(px(12.)).child(
                button("copy-path", if self.copied { "已复制" } else { "复制路径" }).on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Some(file) = &this.file {
                            cx.write_to_clipboard(ClipboardItem::new_string(file.path.display().to_string()));
                            this.copied = true;
                            cx.notify();
                        }
                    },
                )),
            ))
    }
}

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drop_slow_wrap(window, cx);
        let base = div().size_full().flex().flex_col().overflow_hidden();
        let Some(file) = self.file.clone() else {
            let hint = "在中间一栏选一个文件，这里显示它的内容。";
            return base.child(blank("没有选中文件", hint, cx).id("no-file").test_support()).into_any_element();
        };
        let mut context = KeyContext::default();
        context.add("PreviewBody");
        let body =
            if self.show_info { self.info(&file, cx).into_any_element() } else { self.content(&file, window, cx) };
        let focus = self.focus_target(cx);
        let own_focus = focus != self.body;
        base.child(self.header(&file, cx))
            .child(self.tabs(&file, cx))
            .when(self.finding && self.searchable(), |d| d.child(self.find_bar(cx)))
            .children(if self.show_info { None } else { self.strip(cx) })
            .child(
                div()
                    .id("preview-body")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .when(!own_focus, |d| {
                        d.key_context(context)
                            .track_focus(&self.body)
                            .on_action(cx.listener(|this, _: &Down, w, cx| this.scroll(LINE, w, cx)))
                            .on_action(cx.listener(|this, _: &Up, w, cx| this.scroll(-LINE, w, cx)))
                            .on_action(cx.listener(|this, _: &Left, w, cx| this.scroll_sideways(-LINE, w, cx)))
                            .on_action(cx.listener(|this, _: &Right, w, cx| this.scroll_sideways(LINE, w, cx)))
                            .on_action(cx.listener(|this, _: &PageDown, w, cx| {
                                let page = this.page(cx);
                                this.scroll(page, w, cx);
                            }))
                            .on_action(cx.listener(|this, _: &PageUp, w, cx| {
                                let page = this.page(cx);
                                this.scroll(-page, w, cx);
                            }))
                            .on_action(cx.listener(|this, _: &First, w, cx| this.scroll(px(-1e7), w, cx)))
                            .on_action(cx.listener(|this, _: &Last, w, cx| this.scroll(px(1e7), w, cx)))
                    })
                    .child(body)
                    .child(focus_ring(&focus)),
            )
            .child(trace::first_paint(matches!(self.view, View::Loading)))
            .into_any_element()
    }
}

fn walk(editor: &mut EditorState, forward: bool, cx: &mut Context<EditorState>) {
    if forward {
        editor.next_search_match(cx)
    } else {
        editor.previous_search_match(cx)
    };
}

/// 跳到屏幕外的一行时，组件只滚了上下，那一行排过版才会调左右。等它画出来，再退一步、走回来。
///
/// 按来时的方向走回来，上下位置不变。
fn settle_sideways(forward: bool, cx: &mut Context<EditorState>) {
    cx.spawn(async move |editor, cx| {
        cx.background_executor().timer(Duration::from_millis(40)).await;
        _ = editor.update(cx, |editor, cx| {
            walk(editor, !forward, cx);
            walk(editor, forward, cx);
        });
    })
    .detach();
}

/// 文档里的图片：只认同一个项目里的相对路径，不下载网络图片。
fn image_source(root: &Path, file: &FileInfo, uri: &SharedUri, images: &Images, this: EntityId) -> ImageSource {
    let uri: &str = uri.as_ref();
    let local = !uri.contains("://") && !uri.starts_with("data:");
    // 很多编辑器把空格和中文写成 `%20` 这样；先解码，再检查在不在项目里。
    let linked = || percent_decode(uri).and_then(|uri| file.linked(root, &uri)).or_else(|| file.linked(root, uri));
    let Some(path) = local.then(linked).flatten().filter(|path| is_bitmap(path)) else {
        return ImageSource::from(Path::new("").to_owned());
    };
    let (path, images): (Arc<Path>, _) = (path.into(), images.clone());
    ImageSource::Custom(Arc::new(move |window, cx| {
        let Ok(stamp) = std::fs::metadata(&path).and_then(|m| Ok((m.modified()?, m.len()))) else {
            return missing(window, cx);
        };
        let mut known = images.lock().unwrap();
        let old = known.get(&path).map(|image| (image.stamp == stamp, image.huge));
        let huge = match old {
            Some((true, huge)) => huge,
            _ => {
                // 图片换了内容，解码结果和纹理都是旧的。
                if let Some((_, false)) = old {
                    drop_inline(path.clone(), window, cx);
                }
                let huge = dimensions(&path)
                    .is_some_and(|(w, h)| w.max(h) > INLINE_SIDE || u64::from(w) * u64::from(h) > INLINE_PIXELS);
                known.insert(path.clone(), Inline { stamp, huge });
                if huge || old.is_some_and(|(_, huge)| huge) {
                    // 这一帧的说明已经排好了，下一帧再更新。
                    window.on_next_frame(move |_, cx| cx.notify(this));
                }
                huge
            }
        };
        if huge {
            missing(window, cx)
        } else {
            window.use_asset::<ImgResourceLoader>(&Resource::Path(path.clone()), cx)
        }
    }))
}

type Loaded = Option<Result<Arc<RenderImage>, ImageCacheError>>;

/// 显示成缺图片的样子。
fn missing(window: &mut Window, cx: &mut App) -> Loaded {
    window.use_asset::<ImgResourceLoader>(&Resource::Path(Path::new("").into()), cx)
}

/// GPUI 不会自己释放图片：解码结果留在资源缓存里，纹理留在显存里。
fn drop_inline(path: Arc<Path>, window: &mut Window, cx: &mut App) {
    let resource = Resource::Path(path);
    if let Some(Ok(image)) = cx.fetch_asset::<ImgResourceLoader>(&resource) {
        _ = window.drop_image(image);
    }
    cx.remove_asset::<ImgResourceLoader>(&resource);
}

fn huge_note(images: &Images) -> Option<String> {
    let images = images.lock().unwrap();
    let huge = images.iter().filter(|(_, image)| image.huge);
    let names: Vec<_> = huge.filter_map(|(path, _)| path.file_name()?.to_str()).collect();
    (!names.is_empty()).then(|| format!("有图片太大，没有在文档里显示，请在列表里单独打开：{}。", names.join("、")))
}

/// 只看文件头，不解码。
fn dimensions(path: &Path) -> Option<(u32, u32)> {
    image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_dimensions().ok()
}

/// 解开 `%20` 这类写法；没有这种写法，或解出来不是 UTF-8 时返回 `None`。
fn percent_decode(uri: &str) -> Option<String> {
    let mut out = Vec::with_capacity(uri.len());
    let mut rest = uri.as_bytes();
    while let [first, tail @ ..] = rest {
        let hex = |b: &u8| char::from(*b).to_digit(16);
        (out, rest) = match (first, tail) {
            (b'%', [a, b, tail @ ..]) if hex(a).is_some() && hex(b).is_some() => {
                out.push((hex(a)? * 16 + hex(b)?) as u8);
                (out, tail)
            }
            _ => {
                out.push(*first);
                (out, tail)
            }
        };
    }
    String::from_utf8(out).ok().filter(|decoded| decoded != uri && !decoded.contains('\0'))
}

/// GPUI 把认不出格式的都当 SVG，而 SVG 可以再引用磁盘上任意位置的图片，所以只看内容、不看扩展名，只放行位图。
fn is_bitmap(path: &Path) -> bool {
    let mut head = Vec::new();
    let read = std::fs::File::open(path).and_then(|f| f.take(64).read_to_end(&mut head));
    read.is_ok() && image::guess_format(&head).is_ok()
}

/// 本地时间，精确到分。
pub fn when(time: jiff::Timestamp) -> String {
    time.to_zoned(jiff::tz::TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string()
}

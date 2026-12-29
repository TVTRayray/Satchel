//! 右侧详情：预览、文件内查找、页内编辑、信息和外部打开。

use crate::{
    actions::*,
    assets::{file_icon, file_icon_color},
    edit::Original,
    find,
    history::{self, History, HistoryEvent},
    kind::{Kind, Opener},
    listing::Place,
    load::{self, Content, ENCODINGS, Options, SMALL_TEXT, TextDoc},
    memory,
    picture::{Picture, Zoom},
    store::Store,
    table_view::Sheet,
    theme::{bold, colors, note},
    trace,
    widgets::{Probe as _, badge, blank, button, card, focus_ring, icon, tab, tool},
};
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, CursorStyle, Entity, EntityId, EntityInputHandler as _, EventEmitter,
    FocusHandle, Focusable as _, ImageCacheError, ImageSource, ImgResourceLoader, KeyContext, ListOffset, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, RenderImage, Resource, Role, ScrollEvent, SharedString, SharedUri,
    Subscription, Task, Window, canvas,
    component::{
        Disableable as _, Icon, Sizable as _, Theme,
        button::ButtonVariants as _,
        highlighter::HighlightTheme,
        input::{Editor, EditorState, Input, InputEvent, InputState, Paste},
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
        table::{DataTable, TableState},
        text::{RangeHighlight, TextView, TextViewState, TextViewStyle},
    },
    div,
    prelude::*,
    px, relative, rems,
};
use satchel_core::{Error, FileInfo, Input as Source, NewFile};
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
    /// 点击面包屑跳转到对应客户/项目/任务。
    Navigate(Place),
    // 下面三个由主窗口执行：可能要先问未保存的修改，做完还要提示和提供撤销。
    Relocate,
    Delete,
    Revert(u32),
    /// 不改了，回到预览。
    Leave,
    /// 在编辑器里粘贴了没有文字的内容。
    PasteImage,
    /// 保存成功，`version` 是修改前的内容留作了第几版。
    Saved {
        file: Box<FileInfo>,
        version: Option<u32>,
    },
    /// 放弃了自己的修改，它留作第几版。
    Stashed(Option<u32>),
    /// 编辑结束，没有未保存的修改了。
    EditClosed,
    /// 没能保存，修改还在编辑器里。
    EditKept,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Preview,
    Versions,
    Info,
}

/// 正在进行的编辑。编辑器本身在 [`View::Text`] 里。
struct Edit {
    /// 每次编辑都不同。保存等操作完成时据此确认还是当初那一次。
    id: u64,
    original: Original,
    saving: bool,
    clash: Option<Clash>,
    _changes: Subscription,
}

/// 编辑期间文件出了什么事。这时不能直接保存，要用户选。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Clash {
    /// 内容被改过。
    Changed,
    /// 文件不见了，附上原因。
    Gone(String),
    /// 改名以后成了不能在这里修改的类型，附上原因。
    Locked(&'static str),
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
    tab: Tab,
    edit: Option<Edit>,
    history: Option<(Entity<History>, Subscription)>,
    copied: bool,
    copied_content: bool,
    split_preview: bool,
    split_md: Option<Entity<TextViewState>>,
    split_images: Images,
    view: View,
    encoding: &'static str,
    /// 有字节没能解码。
    lossy: bool,
    /// 认不出编码，要让用户能自己选。
    undecided: bool,
    text_len: usize,
    notes: Vec<String>,
    /// 外部打开失败等，显示到换文件为止。
    problem: Option<String>,
    /// 换文件、换编码都加一，旧的读取结果据此丢弃。
    generation: u64,
    /// 编辑过几次，用来给每次编辑编号。
    edits: u64,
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
            tab: Tab::Preview,
            edit: None,
            history: None,
            copied: false,
            copied_content: false,
            split_preview: false,
            split_md: None,
            split_images: Images::default(),
            view: View::Loading,
            encoding: "",
            lossy: false,
            undecided: false,
            text_len: 0,
            notes: Vec::new(),
            problem: None,
            generation: 0,
            edits: 0,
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
        if let (Some(file), Some((history, _)), true) = (&file, &self.history, same) {
            history.update(cx, |h, cx| h.follow(file, window, cx));
        }
        if let (true, Some(new), Some(edit)) = (same, &file, &self.edit) {
            let differs = new.revision != edit.original.revision;
            let saving = edit.saving;
            let renamed = self.file.as_ref().is_some_and(|old| old.name != new.name);
            let locked = load::why_readonly(&new.name, 0).map(Clash::Locked);
            let dirty = self.dirty(cx);
            self.file = file;
            cx.notify();
            if saving {
                // 结果马上回来，由它决定。
            } else if !dirty && (differs || renamed) {
                self.start_edit(window, cx);
            } else if let Some(edit) = &mut self.edit {
                edit.clash = locked.or(differs.then_some(Clash::Changed));
            }
            return;
        }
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
        self.copied_content = false;
        self.split_preview = false;
        self.split_md = None;
        self.tab = Tab::Preview;
        self.history = None;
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
            View::Text(editor) if self.tab == Tab::Preview => editor.focus_handle(cx),
            View::Table(table) if self.tab == Tab::Preview => table.focus_handle(cx),
            _ => self.body.clone(),
        }
    }

    pub fn open_external(&mut self, cx: &mut Context<Self>) {
        if let Some(file) = &self.file {
            self.problem = Opener::of(&file.name, &self.open_with).run(&file.path).err();
            cx.notify();
        }
    }

    // ---- 编辑 ----

    pub fn editing(&self) -> bool {
        self.edit.is_some()
    }

    /// 正在保存，还不知道成不成。这时编辑器是只读的。
    pub fn saving(&self) -> bool {
        self.edit.as_ref().is_some_and(|edit| edit.saving)
    }

    /// 有没有未保存的修改。没上屏的字也在编辑器的文字里，同样算；没保存完的也算。
    pub fn dirty(&self, cx: &App) -> bool {
        let (Some(edit), View::Text(editor)) = (&self.edit, &self.view) else { return false };
        let editor = editor.read(cx);
        edit.saving || editor.text().len() != edit.original.text.len() || editor.value() != edit.original.text
    }

    /// 现在为什么不能修改；能改时为空。
    fn readonly_reason(&self, file: &FileInfo) -> Option<&'static str> {
        load::why_readonly(&file.name, file.size).or(match &self.view {
            View::Loading | View::Failed(_) => Some("内容还没有读出来"),
            View::Unavailable(_) if file.size > 0 => Some("不是 UTF-8 编码的文本，要用外部软件修改"),
            View::Text(_) | View::Markdown(_) | View::Table(_) if self.encoding != "UTF-8" || self.lossy => {
                Some("不是 UTF-8 编码的文本，要用外部软件修改")
            }
            _ => None,
        })
    }

    /// 重新读一遍全文再开始，预览里的内容可能不全，也可能已经旧了。
    pub fn start_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file.clone() else { return };
        self.generation += 1;
        let generation = self.generation;
        let store = self.store.clone();
        self._load = cx.spawn_in(window, async move |this, cx| {
            let work = async move { store.open_file(&file).and_then(|opened| load::load_original(&file, opened)) };
            let result = cx.background_executor().spawn(work).await;
            _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                // 重新读的这段时间里用户已经开始改了：不能换掉编辑器，当作被别人改过。
                if this.dirty(cx) {
                    if let Some(edit) = &mut this.edit
                        && edit.clash.is_none()
                        && result.as_ref().map_or(true, |new| new.revision != edit.original.revision)
                    {
                        edit.clash = Some(Clash::Changed);
                    }
                    return cx.notify();
                }
                match result {
                    Ok(original) => this.edit_text(original, window, cx),
                    Err(e) => {
                        this.edit = None;
                        this.problem = Some(format!("不能在这里修改：{e}"));
                        this.load(true, window, cx);
                    }
                }
            });
        });
    }

    fn edit_text(&mut self, original: Original, window: &mut Window, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.view, View::Loading);
        let offset = if let View::Text(editor) = &old { Some(editor.read(cx).scroll_offset()) } else { None };
        self.release(old, window, cx);
        self.tab = Tab::Preview;
        self.problem = None;
        self.wrap_note = None;
        self.wrapped_at = None;
        self.notes.clear();
        (self.encoding, self.lossy, self.undecided) = ("UTF-8", false, false);
        self.text_len = original.text.len();
        if self.text_len > SLOW_WRAP {
            self.wrap = Some(false);
        }
        let wrap = self.wraps();
        let language = self.file.as_ref().map_or("plaintext", |f| crate::kind::language(&f.name));
        let editor = cx.new(|cx| {
            // 只用来快速更正：不自动补括号，也不自动调整缩进。
            let mut state = EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .soft_wrap(wrap)
                .auto_close(false)
                .smart_indent(false)
                .searchable(false)
                .replaceable(false);
            state.set_value(original.text.clone(), window, cx);
            if let Some(offset) = offset {
                state.set_scroll_offset(offset, cx);
            }
            state
        });
        let _changes = cx.subscribe(&editor, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                // 查找的计数和高亮跟着文字更新。组件库会把当前这一处退回第一个；
                // 换一次查找词，它才会从现在看到的位置重新数起。
                if let (true, View::Text(editor)) = (this.finding, &this.view) {
                    let query = this.query.read(cx).value().to_string();
                    editor.update(cx, |e, cx| {
                        e.set_search_query("", true, cx);
                        e.set_search_query(query, true, cx);
                    });
                }
                if let (true, Some(md_state), View::Text(editor)) = (this.split_preview, &this.split_md, &this.view) {
                    let text = editor.read(cx).value().to_string();
                    md_state.update(cx, |s, cx| s.set_text(&text, cx));
                }
                cx.notify();
            }
        });
        self.view = View::Text(editor);
        self.edits += 1;
        self.edit = Some(Edit { id: self.edits, original, saving: false, clash: None, _changes });
        self.focus_body(window, cx);
        if self.finding {
            self.search(false, cx);
        }
        cx.notify();
    }

    /// 编辑器里现在的内容，写成文件是什么样；没有改动时里层为空。正在组字时不给，拼音不能写进文件。
    fn edited_bytes(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Option<Vec<u8>>> {
        let (Some(edit), View::Text(editor)) = (&self.edit, &self.view) else { return None };
        if edit.saving {
            return None;
        }
        if editor.update(cx, |e, cx| e.marked_text_range(window, cx)).is_some() {
            self.problem = Some("还有没上屏的字。上屏或取消之后再保存。".into());
            self.focus_body(window, cx);
            cx.notify();
            return None;
        }
        Some(edit.original.changed(&editor.read(cx).value()))
    }

    /// 保存。编辑期间文件被别人改过时不写，等用户选。
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.edit else { return cx.emit(PreviewEvent::EditClosed) };
        if edit.saving {
            return;
        }
        if edit.clash.is_some() {
            cx.emit(PreviewEvent::EditKept);
            return;
        }
        let expected = Some(edit.original.revision.clone());
        self.write(expected, window, cx);
    }

    /// `expected` 为空表示用户已经知道文件被改过，仍要保留自己的；对方的内容会留作旧版本。
    fn write(&mut self, expected: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let bytes = match self.edited_bytes(window, cx) {
            Some(Some(bytes)) => bytes,
            Some(None) => return self.close_edit(window, cx),
            None => return cx.emit(PreviewEvent::EditKept),
        };
        let Some(file) = &self.file else { return };
        let target = satchel_core::Target { expected, ..history::target(file) };
        self.commit(window, cx, move |s| {
            let changed = s.write(&target, Source::Reader(&mut &bytes[..]))?;
            Ok((changed.file, changed.saved_version))
        });
    }

    /// 文件已经不在了，把编辑器里的内容重新存进去。在回收站里的先恢复，位置和旧版本都不变。
    fn store_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(changed) = self.edited_bytes(window, cx) else { return };
        let (Some(file), Some(edit)) = (&self.file, &self.edit) else { return };
        let bytes = changed.unwrap_or_else(|| edit.original.bytes());
        let new = NewFile {
            project: history::target(file).project,
            task: Some(file.task.clone()),
            usage: file.usage,
            name: Some(file.name.clone()),
            tags: file.tags.clone(),
            remove_source: false,
        };
        let id = file.id.clone();
        self.commit(window, cx, move |s| {
            let trash = s.trash(&satchel_core::Scope::All)?.entries;
            let Some(item) = trash.iter().filter(|t| t.file == id).max_by_key(|t| t.deleted_at) else {
                return Ok((s.add(Source::Reader(&mut &bytes[..]), &new)?.file, None));
            };
            let back = s.restore(&item.trash_id, None)?;
            let changed = s.write(&history::target(&back), Source::Reader(&mut &bytes[..]))?;
            Ok((changed.file, changed.saved_version))
        });
    }

    fn commit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&satchel_core::Satchel) -> satchel_core::Result<(FileInfo, Option<u32>)> + Send + 'static,
    ) {
        let Some(edit) = &mut self.edit else { return };
        edit.saving = true;
        self.problem = None;
        let (store, id) = (self.store.clone(), edit.id);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_executor().spawn(async move { store.run(work) }).await;
            _ = this.update_in(cx, |this, window, cx| {
                // 主窗口会等保存完再离开；万一已经不是那次编辑了，绝不能碰现在的。
                let Some(edit) = this.edit.as_mut().filter(|edit| edit.id == id) else { return };
                edit.saving = false;
                match result {
                    Ok((file, version)) => {
                        cx.emit(PreviewEvent::Saved { file: Box::new(file.clone()), version });
                        this.file = Some(file);
                        this.close_edit(window, cx);
                    }
                    Err(e) => {
                        if matches!(e, Error::Conflict { .. }) {
                            edit.clash = Some(Clash::Changed);
                        } else {
                            this.problem = Some(format!("没有保存：{e}"));
                        }
                        cx.emit(PreviewEvent::EditKept);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 放弃自己的修改，看文件现在的内容；自己的那份留作旧版本。
    fn take_theirs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let bytes = match self.edited_bytes(window, cx) {
            Some(Some(bytes)) => bytes,
            Some(None) => return self.close_edit(window, cx),
            None => return,
        };
        let (Some(edit), Some(file)) = (&mut self.edit, &self.file) else { return };
        edit.saving = true;
        let (store, target, id) = (self.store.clone(), history::target(file), edit.id);
        cx.spawn_in(window, async move |this, cx| {
            let work = async move { store.run(|s| s.stash(&target, Source::Reader(&mut &bytes[..]))) };
            let result = cx.background_executor().spawn(work).await;
            _ = this.update_in(cx, |this, window, cx| {
                let Some(edit) = this.edit.as_mut().filter(|edit| edit.id == id) else { return };
                edit.saving = false;
                match result {
                    Ok(version) => {
                        cx.emit(PreviewEvent::Stashed(version));
                        this.close_edit(window, cx);
                    }
                    Err(e) => {
                        this.problem = Some(format!("你的修改没能留作旧版本，还在编辑器里：{e}"));
                        cx.emit(PreviewEvent::EditKept);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// 结束编辑，回到预览。没保存的修改就此丢掉，调用前要问过。
    pub fn close_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit.take().is_some() {
            self.problem = None;
            self.load(true, window, cx);
        }
        cx.emit(PreviewEvent::EditClosed);
    }

    /// 正在编辑的文件不见了。修改留在编辑器里，由用户决定。
    pub fn lost(&mut self, why: String, cx: &mut Context<Self>) {
        if let Some(edit) = &mut self.edit {
            edit.clash = Some(Clash::Gone(why));
            cx.notify();
        }
    }

    // ---- 载入 ----

    /// 撤下现在的内容。图片要从显存移除。
    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit = None;
        let old = std::mem::replace(&mut self.view, View::Loading);
        self.release(old, window, cx);
        self.found = Found::Nothing;
        self.current = 0;
        self.notes.clear();
        self.encoding = "";
        self.lossy = false;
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
        self.lossy = false;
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
                (self.encoding, self.lossy) = (data.encoding, data.lossy);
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
        (self.encoding, self.lossy) = (doc.encoding, doc.lossy);
        self.text_len = doc.text.len();
        self.notes = doc.notes();
    }

    pub fn wraps(&self) -> bool {
        self.wrap.unwrap_or(self.text_len <= SMALL_TEXT)
    }

    /// 每 MB 要排约 2 秒，太大的内容一点就会卡住几十秒，不提供。
    fn can_wrap(&self) -> bool {
        self.text_len <= if self.edit.is_some() { SLOW_WRAP } else { load::TEXT_LIMIT as usize }
    }

    fn toggle_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on = !self.wraps();
        self.wrap = Some(on);
        if let (Some(_), View::Text(editor)) = (&self.edit, &self.view) {
            // 重新载入会丢掉修改。编辑时只对不会停顿的大小提供这个按钮。
            editor.clone().update(cx, |e, cx| e.set_soft_wrap(on, window, cx));
            return cx.notify();
        }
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
        self.tab == Tab::Preview
            && matches!(self.view, View::Text(_) | View::Markdown(_) | View::Table(_) | View::Loading)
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
        let c = colors(cx);
        let opener = Opener::of(&file.name, &self.open_with);
        let client = file.client.clone();
        let proj = satchel_core::ProjectName::new(&file.client, &file.project).ok();
        let task = file.task.clone();
        let crumb = |id: &'static str, label: String, target: Place| {
            div()
                .id(id)
                .cursor_pointer()
                .text_color(c.muted)
                .hover(|s| s.text_color(c.accent))
                .child(label)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(PreviewEvent::Navigate(target.clone()))))
        };
        let sep = || div().text_color(c.strong_line).child("/");
        let mut breadcrumbs = div().flex().flex_wrap().items_center().gap(px(5.)).text_size(px(12.)).child(crumb(
            "crumb-client",
            client.clone(),
            Place::Client(client),
        ));
        if let Some(p) = proj {
            let p_name = p.name.clone();
            breadcrumbs = breadcrumbs
                .child(sep())
                .child(crumb("crumb-project", p_name, Place::Project(p.clone())))
                .child(sep())
                .child(crumb("crumb-task", task.clone(), Place::Task(p, task)));
        }
        if let Some(usage) = file.usage {
            breadcrumbs = breadcrumbs.child(sep()).child(badge(usage.as_str(), cx));
        }
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .px(px(14.))
            .py(px(10.))
            .bg(c.card)
            .when(self.alone, |d| {
                d.child(button("back", "返回").on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::Back))))
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(160.))
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(icon(file_icon(&file.name), cx).text_color(file_icon_color(&file.name, c.dark)))
                            .child(
                                div()
                                    .id("file-title")
                                    .test_support()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(17.))
                                    .font_weight(bold())
                                    .child(SharedString::from(file.name.clone())),
                            ),
                    )
                    .child(breadcrumbs),
            )
            .child(
                button("open-external", opener.label())
                    .tooltip("Ctrl+O")
                    .on_click(cx.listener(|this, _, _, cx| this.open_external(cx))),
            )
            .child(
                button("relocate", "改名或移动").on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::Relocate))),
            )
            .child(button("delete", "删除").danger().on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::Delete))))
    }

    fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        if let (Tab::Versions, None, Some(file)) = (tab, &self.history, &self.file) {
            let (store, file) = (self.store.clone(), file.clone());
            let history = cx.new(|cx| History::new(store, file, window, cx));
            let events = cx.subscribe(&history, |this, _, event, cx| match event {
                HistoryEvent::Revert(n) => cx.emit(PreviewEvent::Revert(*n)),
                HistoryEvent::Open(n) => this.open_version(*n, cx),
            });
            self.history = Some((history, events));
        } else if tab == Tab::Versions {
            // 留底和清理都不改文件本身，没有别的信号。
            self.reload_history(window, cx);
        }
        cx.notify();
    }

    pub fn reload_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((history, _)) = &self.history {
            history.update(cx, |h, cx| h.reload(window, cx));
        }
    }

    fn open_version(&mut self, version: u32, cx: &mut Context<Self>) {
        let Some(file) = self.file.clone() else { return };
        let (store, opener) = (self.store.clone(), Opener::of(&file.name, &self.open_with));
        cx.spawn(async move |this, cx| {
            let work = async move { store.export(&file, version).and_then(|path| opener.run(&path)) };
            let result = cx.background_executor().spawn(work).await;
            _ = this.update(cx, |this, cx| {
                this.problem = result.err();
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(test)]
    pub fn history(&self) -> Option<Entity<History>> {
        self.history.as_ref().map(|(history, _)| history.clone())
    }

    fn tabs(&self, file: &FileInfo, cx: &mut Context<Self>) -> impl IntoElement {
        let kind = Kind::of(&file.name);
        let shown = self.tab == Tab::Preview;
        let text = shown && matches!(self.view, View::Text(_));
        let editing = self.edit.as_ref().filter(|_| shown);
        let reading = shown && self.edit.is_none();
        let editable = !matches!(kind, Kind::Image | Kind::External);
        let why_not = self.readonly_reason(file);
        let tabs = [
            ("tab-preview", "预览", Tab::Preview),
            ("tab-versions", "版本", Tab::Versions),
            ("tab-info", "信息", Tab::Info),
        ];
        let tabs = tabs.map(|(id, label, which)| {
            tab(id, label, self.tab == which, cx)
                .on_click(cx.listener(move |this, _, window, cx| this.set_tab(which, window, cx)))
                .test_support()
        });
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
            .children(tabs)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .ml_auto()
                    .gap(px(6.))
                    .when_some(editing, |d, edit| {
                        let state = match () {
                            _ if edit.saving => "正在保存……",
                            _ if self.dirty(cx) => "有未保存的修改",
                            _ => "保存时会先留下修改前的版本",
                        };
                        d.child(
                            note(cx)
                                .id("edit-state")
                                .role(Role::Status)
                                .aria_label(state)
                                .test_support()
                                .mr(px(4.))
                                .child(state),
                        )
                    })
                    .when(reading && (self.undecided || !self.encoding.is_empty()), |d| {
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
                    .when(reading && both_ways && !self.encoding.is_empty(), |d| {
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
                    })
                    .when(reading && matches!(self.view, View::Text(_) | View::Markdown(_)), |d| {
                        d.child(
                            tool("copy-content", if self.copied_content { "已复制" } else { "复制内容" }, None)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let text = match &this.view {
                                        View::Text(editor) => Some(editor.read(cx).value().to_string()),
                                        View::Markdown(md) => Some(md.text.to_string()),
                                        _ => None,
                                    };
                                    if let Some(text) = text {
                                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                                        this.copied_content = true;
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .when(reading && editable, |d| {
                        d.child(
                            tool("edit", "编辑", None)
                                .disabled(why_not.is_some())
                                .when_some(why_not, |b, why| b.tooltip(why))
                                .on_click(cx.listener(|this, _, window, cx| this.start_edit(window, cx))),
                        )
                    })
                    .when_some(editing, |d, edit| {
                        let is_md = kind == Kind::Markdown;
                        let saving = edit.saving;
                        let blocked = edit.saving || edit.clash.is_some();
                        d.when(is_md, |d| {
                            d.child(tool("edit-split", "分栏预览", Some(self.split_preview)).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.split_preview = !this.split_preview;
                                    if this.split_preview
                                        && let View::Text(editor) = &this.view
                                    {
                                        let text = editor.read(cx).value().to_string();
                                        let state = cx.new(|cx| TextViewState::markdown(&text, cx));
                                        this.split_md = Some(state);
                                    } else {
                                        this.split_md = None;
                                    }
                                    cx.notify();
                                },
                            )))
                        })
                        .child(
                            button("edit-cancel", "取消")
                                .h(px(26.))
                                .px(px(10.))
                                .disabled(saving)
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::Leave))),
                        )
                        .child(
                            button("edit-save", "保存")
                                .primary()
                                .h(px(26.))
                                .px(px(10.))
                                .tooltip("Ctrl+S")
                                .disabled(blocked)
                                .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                        )
                    }),
            )
    }

    fn paste_markdown_image(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(file) = self.file.clone() else { return false };
        if self.edit.is_none() || Kind::of(&file.name) != Kind::Markdown {
            return false;
        }
        let Some(crate::forms::Picture(bytes, ext)) = crate::forms::clipboard_picture(cx) else {
            return false;
        };
        let Ok(project) = satchel_core::ProjectName::new(&file.client, &file.project) else {
            return false;
        };
        let stamp = jiff::Zoned::now().strftime("%Y%m%d-%H%M%S").to_string();
        let img_name = format!("截图-{stamp}.{ext}");
        let new = NewFile {
            project: Some(project),
            task: Some(file.task.clone()),
            usage: file.usage.or(Some(satchel_core::Usage::Document)),
            name: Some(img_name),
            tags: Vec::new(),
            remove_source: false,
        };
        let store = self.store.clone();
        cx.spawn_in(window, async move |this, cx| {
            let work = async move { store.run(|s| s.add(Source::Reader(&mut &bytes[..]), &new)) };
            let result = cx.background_executor().spawn(work).await;
            _ = this.update_in(cx, |this, window, cx| match result {
                Ok(added) => {
                    let snippet = format!("![截图]({})", added.file.name);
                    if let View::Text(editor) = &this.view {
                        editor.update(cx, |e, cx| e.insert(&snippet, window, cx));
                        if let (true, Some(md_state)) = (this.split_preview, &this.split_md) {
                            let text = editor.read(cx).value().to_string();
                            md_state.update(cx, |s, cx| s.set_text(&text, cx));
                        }
                    }
                    cx.notify();
                }
                Err(e) => {
                    this.problem = Some(format!("图片没能插入：{e}"));
                    cx.notify();
                }
            });
        })
        .detach();
        true
    }

    /// 编辑期间文件被改或不见了：说明情况，给出两条都不丢内容的路。
    fn clash_bar(&self, edit: &Edit, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let c = colors(cx);
        let (text, buttons) = match edit.clash.as_ref()? {
            Clash::Changed => (
                "你编辑的时候，这个文件被别人改过了。保留你的修改，对方的内容会留作旧版本；载入新内容，你的修改会留作旧版本。".to_owned(),
                vec![
                    button("keep-mine", "保留我的修改")
                        .on_click(cx.listener(|this, _, window, cx| this.write(None, window, cx))),
                    button("take-theirs", "载入新内容")
                        .on_click(cx.listener(|this, _, window, cx| this.take_theirs(window, cx))),
                ],
            ),
            Clash::Gone(why) => (
                format!("这个文件现在看不到了：{why}你的修改还在下面，可以重新存入。"),
                vec![
                    button("store-again", "重新存入")
                        .on_click(cx.listener(|this, _, window, cx| this.store_again(window, cx))),
                    button("drop-draft", "放弃修改")
                        .on_click(cx.listener(|this, _, window, cx| this.close_edit(window, cx))),
                ],
            ),
            Clash::Locked(why) => (
                format!("这个文件改了名字，{why}，你的修改存不进去。可以先复制出来，或把名字改回去。"),
                Vec::new(),
            ),
        };
        let buttons = buttons.into_iter().map(|b| b.disabled(edit.saving)).collect::<Vec<_>>();
        Some(
            div()
                .flex_none()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .px(px(14.))
                .py(px(8.))
                .border_b_1()
                .border_color(c.line)
                .bg(c.mark)
                .child(
                    div()
                        .id("clash")
                        .role(Role::Alert)
                        .aria_label(text.clone())
                        .test_support()
                        .flex_1()
                        .min_w(px(200.))
                        .child(text),
                )
                .children(buttons),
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
        let mut notes: Vec<String> = self.notes.iter().cloned().chain(wrapping).chain(huge).collect();
        // 其他标签页里只显示操作出的问题，不显示关于预览的说明。
        if self.tab != Tab::Preview {
            notes.clear();
        }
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
            View::Text(editor) => {
                let this = cx.entity().downgrade();
                let ed = Editor::new(editor)
                    .h(relative(1.))
                    .bordered(false)
                    .readonly(self.edit.as_ref().is_none_or(|e| e.saving))
                    .aria_label(file.name.clone())
                    // 有文字就照常粘贴；没有文字时，编辑 Markdown 直接存图并插链接，其余交给主窗口。
                    .on_paste(move |item, window, cx| {
                        let textless = item.text().is_none_or(|t| t.is_empty());
                        if !textless {
                            return false;
                        }
                        if this.update(cx, |p, cx| p.paste_markdown_image(window, cx)).unwrap_or(false) {
                            return true;
                        }
                        this.update(cx, |_, cx| cx.emit(PreviewEvent::PasteImage)).is_ok()
                    });
                if self.edit.is_some()
                    && self.split_preview
                    && let Some(md_state) = &self.split_md
                {
                    let c = colors(cx);
                    let root = self.root.clone();
                    let file_clone = file.clone();
                    let images = self.split_images.clone();
                    let this_id = cx.entity_id();
                    let theme = Theme::global(cx);
                    let style = TextViewStyle {
                        heading_base_font_size: px(15.),
                        highlight_theme: theme.highlight_theme.clone() as Arc<HighlightTheme>,
                        is_dark: c.dark,
                        ..TextViewStyle::default()
                    }
                    .paragraph_gap(rems(0.7));
                    let preview_pane = div().flex_1().min_w_0().h_full().border_l_1().border_color(c.line).child(
                        TextView::new(md_state)
                            .size_full()
                            .scrollable(true)
                            .selectable(true)
                            .style(style)
                            .image_source(move |uri| image_source(&root, &file_clone, uri, &images, this_id))
                            .px(px(16.))
                            .py(px(14.)),
                    );
                    div()
                        .size_full()
                        .flex()
                        .child(div().flex_1().min_w_0().h_full().child(ed))
                        .child(preview_pane)
                        .into_any_element()
                } else {
                    ed.into_any_element()
                }
            }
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
        let step_zoom = |delta: i32, this: &mut Self, window: &Window, cx: &mut Context<Self>| {
            if let View::Picture(p) = &this.view {
                let factor = window.scale_factor();
                let current = p.borrow().percent(factor) as i32;
                let next = (current + delta).clamp(25, 400) as u32;
                p.borrow_mut().set_zoom(Zoom::Percent(next), factor);
                cx.notify();
            }
        };
        let zoom_out = button("zoom-out", "−").tooltip("缩小").on_click(cx.listener(move |this, _, window, cx| {
            step_zoom(-25, this, window, cx);
        }));
        let zoom_in = button("zoom-in", "+").tooltip("放大").on_click(cx.listener(move |this, _, window, cx| {
            step_zoom(25, this, window, cx);
        }));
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
                    .child(zoom_out)
                    .child(zoom_in)
                    .children(buttons)
                    .child(note(cx).child(format!("{size}，显示为 {percent}%（Ctrl+滚轮缩放，双击适应宽度）"))),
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
                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                            if e.click_count == 2 {
                                if let View::Picture(p) = &this.view {
                                    p.borrow_mut().set_zoom(Zoom::FitWidth, window.scale_factor());
                                    this.drag = None;
                                    cx.notify();
                                }
                                return;
                            }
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
                            let factor = window.scale_factor();
                            let delta = e.delta.pixel_delta(LINE);
                            if e.modifiers.control {
                                let step = if f32::from(delta.y) > 0. { 15 } else { -15 };
                                let current = p.borrow().percent(factor) as i32;
                                let next = (current + step).clamp(25, 400) as u32;
                                p.borrow_mut().set_zoom(Zoom::Percent(next), factor);
                            } else {
                                p.borrow_mut().pan(delta, factor);
                            }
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
        div().id("info").test_support().size_full().overflow_y_scrollbar().px(px(18.)).py(px(16.)).child(
            card(cx)
                .w_full()
                .children(rows.into_iter().map(|(label, value)| {
                    div()
                        .flex()
                        .gap(px(12.))
                        .py(px(6.))
                        .border_b_1()
                        .border_color(c.line)
                        .child(note(cx).w(px(72.)).flex_none().child(label))
                        .child(div().flex_1().min_w_0().child(value))
                }))
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .pt(px(8.))
                        .child(
                            button("retag", "修改用途和标签")
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::Relocate))),
                        )
                        .child(button("copy-path", if self.copied { "已复制" } else { "复制路径" }).on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some(file) = &this.file {
                                    cx.write_to_clipboard(ClipboardItem::new_string(file.path.display().to_string()));
                                    this.copied = true;
                                    cx.notify();
                                }
                            }),
                        )),
                ),
        )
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
        let body = match (self.tab, &self.history) {
            (Tab::Info, _) => self.info(&file, cx).into_any_element(),
            (Tab::Versions, Some((history, _))) => history.clone().into_any_element(),
            _ => self.content(&file, window, cx),
        };
        let edit = self.edit.as_ref().filter(|_| self.tab == Tab::Preview);
        let clash = edit.and_then(|edit| self.clash_bar(edit, cx).map(IntoElement::into_any_element));
        let focus = self.focus_target(cx);
        let own_focus = focus != self.body;
        base.child(self.header(&file, cx))
            .child(self.tabs(&file, cx))
            .when(self.finding && self.searchable(), |d| d.child(self.find_bar(cx)))
            .children(clash)
            .children(self.strip(cx))
            .child(
                div()
                    .id("preview-body")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    // 只读的编辑器会吞掉粘贴，不能毫无反应。
                    .when(self.edit.is_none(), |d| {
                        d.capture_action(cx.listener(|_, _: &Paste, _, cx| {
                            cx.stop_propagation();
                            cx.emit(PreviewEvent::PasteImage);
                        }))
                    })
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

//! 界面行为的自动测试：无窗口运行，数据都在临时目录里。

use crate::{actions, assets, history, listing::Place, load::GAP, shell::Shell, store::Store, theme};
use gpui_kit::{
    AnyWindowHandle, App, Bounds, ClipboardItem, ElementInputHandler, Entity, ExternalPaths, FileDropEvent, Image,
    ImageFormat, Pixels, PlatformInput, Point, TestAppContext, Window, WindowBounds, WindowOptions,
    component::WindowExt as _,
    prelude::*,
    px, size,
    test::{TestAppContextExt as _, TestInput, TestQueryExt as _, TestWindowExt as _},
};
use satchel_core::{Caller, Config, Error, FileInfo, Input, NewFile, Permissions, Registration, Satchel};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(5);

struct Fixture {
    _tmp: TempDir,
    base: PathBuf,
    /// 为空表示还没有配置文件。
    config: Arc<Mutex<Option<Config>>>,
}

impl Fixture {
    fn new() -> Fixture {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        for name in ["store", "index", "config", "code"] {
            fs::create_dir(base.join(name)).unwrap();
        }
        let config = Config {
            path: base.join("config/config.toml"),
            root: base.join("store"),
            permissions: Permissions::default(),
            open_with: BTreeMap::new(),
        };
        let f = Fixture { _tmp: tmp, base, config: Arc::new(Mutex::new(Some(config))) };
        let report = Registration {
            client: Some("演示客户".into()),
            name: Some("报表".into()),
            repos: vec![f.base.join("code")],
        };
        f.agent_nowhere().register(&report).unwrap();
        f
    }

    fn open(&self, caller: Caller, at: Option<&str>) -> Satchel {
        let config = self.config_now().unwrap();
        Satchel::with_config(caller, config, &self.base.join("index"), at.map(|d| self.base.join(d)).as_deref())
            .unwrap()
    }

    /// 写过配置文件的按文件来，与真实程序一样；其余测试直接用内存里的。
    fn config_now(&self) -> satchel_core::Result<Config> {
        read_config(&self.base, &self.config)
    }

    fn agent_nowhere(&self) -> Satchel {
        self.open(Caller::agent("Claude").unwrap(), None)
    }

    fn agent(&self) -> Satchel {
        self.open(Caller::agent("Claude").unwrap(), Some("code"))
    }

    fn add(&self, name: &str, content: &str) -> FileInfo {
        let new = NewFile { task: Some("日报".into()), name: Some(name.into()), ..NewFile::default() };
        self.agent().add(Input::Reader(&mut content.as_bytes()), &new).unwrap().file
    }

    fn store(&self) -> Store {
        let (config, base) = (self.config.clone(), self.base.clone());
        let open =
            move || Satchel::with_config(Caller::human(), read_config(&base, &config)?, &base.join("index"), None);
        // 文件系统通知来自别的线程，时机不定；这里不接它，由测试自己发信号。真实的通知在 store.rs 里测。
        Store::new(open, async_channel::bounded(1).0)
    }

    fn window(&self, cx: &mut TestAppContext, width: f32) -> Ui {
        let store = self.store();
        cx.update(|cx| {
            gpui_kit::init(cx);
            actions::bind(cx);
            theme::apply(false, cx);
            let bounds = Bounds::new(Point::default(), size(px(width), px(800.)));
            let options =
                WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..WindowOptions::default() };
            let build = |window: &mut Window, cx: &mut App| {
                cx.new(|cx| Shell::new(store, async_channel::bounded(1), window, cx))
            };
            let (handle, shell) = gpui_kit::open_window(options, cx, build).unwrap();
            Ui { handle, shell }
        })
    }
}

fn read_config(base: &Path, memory: &Mutex<Option<Config>>) -> satchel_core::Result<Config> {
    let file = base.join("config/config.toml");
    if file.exists() {
        return Config::read(file);
    }
    memory.lock().unwrap().clone().ok_or(Error::ConfigMissing(file))
}

struct Ui {
    handle: AnyWindowHandle,
    shell: Entity<Shell>,
}

impl Ui {
    async fn until(&self, cx: &mut TestAppContext, mut ready: impl FnMut(&mut Window, &mut App) -> bool) {
        cx.wait_for(self.handle, WAIT, |window, cx| ready(window, cx)).await;
    }

    fn act<R>(&self, cx: &mut TestAppContext, act: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        cx.update_window(self.handle, |_, window, cx| {
            window.render_frame(cx);
            act(window, cx)
        })
        .unwrap()
    }

    fn refresh(&self, cx: &mut TestAppContext) {
        cx.update(|cx| self.shell.read(cx).request_refresh());
    }

    fn shown(&self, cx: &App) -> Option<String> {
        self.shell.read(cx).preview.read(cx).shown(cx)
    }

    async fn until_shows(&self, cx: &mut TestAppContext, text: &str) {
        self.until(cx, |_, cx| self.shown(cx).is_some_and(|t| t.contains(text))).await;
    }

    /// 等列表里出现这个文件，然后点它。
    async fn open(&self, cx: &mut TestAppContext, name: &str) {
        self.until(cx, |w, _| row(w, name).is_some()).await;
        self.act(cx, |w, cx| {
            let i = row(w, name).unwrap();
            w.click(("row", i), cx);
        });
    }
}

fn row(window: &Window, name: &str) -> Option<usize> {
    rows(window).iter().position(|n| n == name)
}

fn rows(window: &Window) -> Vec<String> {
    window.find_all_by_role(gpui_kit::Role::ListBoxOption).iter().map(|e| e.label().unwrap().to_owned()).collect()
}

fn label(window: &Window, id: &'static str) -> String {
    window.try_find(id).and_then(|e| e.label().map(str::to_owned)).unwrap_or_default()
}

#[gpui_kit::test]
async fn changes_by_others_appear_without_restarting(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = f.window(cx, 1280.);
    ui.until(cx, |w, _| w.try_find("no-rows").is_some()).await;

    let file = f.add("说明.sql", "select 1");
    ui.refresh(cx);
    ui.open(cx, "说明.sql").await;
    ui.until_shows(cx, "select 1").await;

    // 正在看的文件被外部软件改了。
    fs::write(&file.path, "select 2").unwrap();
    ui.refresh(cx);
    ui.until_shows(cx, "select 2").await;

    // 改名后仍是同一个文件。
    let target = satchel_core::Target { file: "说明.sql".into(), ..Default::default() };
    let to = satchel_core::Destination { name: Some("改名.sql".into()), ..Default::default() };
    f.agent().relocate(&target, &to).unwrap();
    ui.refresh(cx);
    ui.until(cx, |w, _| rows(w) == ["改名.sql"]).await;
    ui.until_shows(cx, "select 2").await;

    fs::remove_file(file.path.with_file_name("改名.sql")).unwrap();
    ui.refresh(cx);
    ui.until(cx, |w, _| w.try_find("gone").is_some() && w.try_find("notices").is_some()).await;
}

#[gpui_kit::test]
async fn notices_stay_until_dismissed(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let file = f.add("a.md", "一");
    let ui = f.window(cx, 1280.);
    ui.until(cx, |w, _| row(w, "a.md").is_some()).await;

    // 命令行先发现，也先说过了。
    fs::remove_file(&file.path).unwrap();
    let agent = f.agent();
    agent.list(&Default::default()).unwrap();
    assert_eq!(agent.take_alerts().unwrap().len(), 1);
    ui.refresh(cx);
    ui.until(cx, |w, _| w.try_find("notices").is_some()).await;
    // 再扫几次也不会消失。
    for i in 0..3 {
        f.add(&format!("{i}.md"), "新");
        ui.refresh(cx);
        ui.until(cx, |w, _| rows(w).len() == i + 1).await;
        ui.act(cx, |w, _| assert!(w.try_find("notices").is_some()));
    }
    ui.act(cx, |w, cx| w.click("dismiss", cx));
    let recorded = f.base.join("store/.alerts.json");
    ui.until(cx, |w, _| w.try_find("notices").is_none() && !recorded.exists()).await;
    f.add("后来.md", "新");
    ui.refresh(cx);
    ui.until(cx, |w, _| row(w, "后来.md").is_some()).await;
    ui.act(cx, |w, _| assert!(w.try_find("notices").is_none()));
}

/// 任务的先后由测试框架随机安排，多跑几遍。
#[gpui_kit::test(iterations = 12)]
async fn switching_quickly_never_shows_another_file(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let names = ["a.md", "b.csv", "c.sql", "d.log", "e.md", "f.json"];
    for name in names {
        f.add(name, &format!("内容 {name}\n第二行 {name}"));
    }
    let ui = f.window(cx, 1280.);
    ui.until(cx, |w, _| rows(w).len() == names.len()).await;
    let check = |cx: &App| {
        let preview = ui.shell.read(cx).preview.read(cx);
        let name = preview.file().unwrap().name.clone();
        if let Some(text) = preview.shown(cx).filter(|t| !t.is_empty()) {
            assert!(text.contains(&name), "正在看 {name}，却显示 {text:?}");
        }
    };
    ui.act(cx, |w, cx| w.click(("row", 0usize), cx));
    for (i, key) in ["down", "down", "up", "down", "down", "down", "up", "down"].iter().enumerate() {
        ui.act(cx, |w, cx| w.press(key, cx));
        cx.executor().timer(Duration::from_millis([0, 5, 90, 0][i % 4])).await;
        ui.act(cx, |_, cx| check(cx));
    }
    ui.until(cx, |_, cx| {
        check(cx);
        ui.shown(cx).is_some_and(|t| !t.is_empty())
    })
    .await;
}

#[gpui_kit::test(iterations = 12)]
async fn older_search_results_never_replace_newer_ones(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("一.md", "焦率 coke");
    f.add("二.md", "coke rate");
    f.add("三.md", "无关");
    let ui = f.window(cx, 1280.);
    ui.until(cx, |w, _| rows(w).len() == 3).await;
    ui.act(cx, |w, cx| {
        w.press("ctrl-k", cx);
        w.input("coke", cx);
    });
    // 正好等到开始搜索的那一刻：接着输入时，前一个搜索有时还没开始，有时正在进行，有时已经完成。
    cx.executor().timer(Duration::from_millis(150)).await;
    ui.act(cx, |w, cx| w.input(" rate", cx));
    ui.until(cx, |w, _| label(w, "list-title").contains("找到 1 个")).await;
    ui.act(cx, |w, _| assert_eq!(rows(w), ["二.md"]));
    cx.executor().timer(Duration::from_millis(500)).await;
    ui.act(cx, |w, _| assert_eq!(rows(w), ["二.md"]));

    // 回车进入结果并在文件里标出命中，Esc 逐层退出。
    ui.act(cx, |w, cx| w.press("enter", cx));
    ui.until_shows(cx, "coke rate").await;
    ui.until(cx, |w, _| label(w, "find-count") == "1 / 1").await;
    ui.act(cx, |w, cx| {
        w.press("escape", cx);
        w.press("escape", cx);
    });
    ui.until(cx, |w, _| rows(w).len() == 3).await;
}

#[gpui_kit::test]
async fn find_counts_match_the_text(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let sql = "SELECT rate, Rate FROM t; -- 焦率焦率\n".repeat(300);
    f.add("a.sql", &sql);
    f.add("b.md", "# 焦率\n\n- **焦率** 说明\n\n| 列 | 焦率 |\n|---|---|\n| `焦率` | 1 |\n");
    f.add("c.csv", "名称,值\n焦率,焦率\n\"含,逗号的焦率\",焦率和焦率\n");
    let ui = f.window(cx, 1280.);
    let count = |cx: &mut TestAppContext, query: &'static str| {
        ui.act(cx, |w, cx| {
            w.press("ctrl-f", cx);
            w.press("ctrl-a", cx);
            w.input(query, cx);
        });
    };
    ui.open(cx, "a.sql").await;
    ui.until_shows(cx, "SELECT").await;
    for (query, expected) in [("rate", "1 / 600"), ("焦率", "1 / 600"), ("没有的", "没有找到")] {
        count(cx, query);
        ui.until(cx, |w, _| label(w, "find-count") == expected).await;
    }
    ui.open(cx, "b.md").await;
    ui.until_shows(cx, "说明").await;
    count(cx, "焦率");
    ui.until(cx, |w, _| label(w, "find-count") == "1 / 4").await;
    ui.act(cx, |w, cx| w.press("shift-enter", cx));
    ui.until(cx, |w, _| label(w, "find-count") == "4 / 4").await;
    ui.act(cx, |w, cx| w.press("f3", cx));
    ui.until(cx, |w, _| label(w, "find-count") == "1 / 4").await;
    // 换文件后，查找条还开着就在新文件里接着找。
    ui.open(cx, "c.csv").await;
    ui.until(cx, |w, _| label(w, "find-count") == "1 / 5").await;
}

#[gpui_kit::test]
async fn partly_loaded_text_says_so(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let text = format!("开头标记\n{}结尾标记\n", "2026-12-22 INFO 虚构日志\n".repeat(200_000));
    assert!(text.len() > 5 << 20);
    f.add("大.txt", &text);
    let ui = f.window(cx, 1280.);
    ui.open(cx, "大.txt").await;
    ui.until_shows(cx, "结尾标记").await;
    ui.act(cx, |w, cx| {
        let shown = ui.shown(cx).unwrap();
        assert!(shown.contains("开头标记") && shown.contains(GAP) && shown.len() < 1 << 20);
        assert!(label(w, "notes").contains("查找"), "{}", label(w, "notes"));
    });
}

#[gpui_kit::test]
async fn an_update_keeps_the_scroll_position(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let text = "一行内容\n".repeat(500);
    let file = f.add("长.log", &text);
    let ui = f.window(cx, 1280.);
    ui.open(cx, "长.log").await;
    ui.until_shows(cx, "一行").await;
    let editor = |cx: &App| ui.shell.read(cx).preview.read(cx).editor().unwrap();
    let offset = Point::new(px(0.), px(-1000.));
    ui.act(cx, |_, cx| editor(cx).update(cx, |e, cx| e.set_scroll_offset(offset, cx)));
    ui.until(cx, |_, cx| editor(cx).read(cx).scroll_offset().y == offset.y).await;
    fs::write(&file.path, format!("{text}新的一行\n")).unwrap();
    ui.refresh(cx);
    ui.until_shows(cx, "新的一行").await;
    ui.act(cx, |_, cx| assert_eq!(editor(cx).read(cx).scroll_offset().y, offset.y));
}

#[gpui_kit::test]
async fn setup_problems_are_explained_and_recover(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.md", "一");
    let good = f.config.lock().unwrap().take();
    let ui = f.window(cx, 1280.);
    ui.until(cx, |w, _| w.try_find("obstacle").is_some()).await;

    // 有问题时定时重看，不用用户动手。
    let mut moved = good.clone().unwrap();
    moved.root = f.base.join("没有");
    *f.config.lock().unwrap() = Some(moved);
    cx.executor().timer(Duration::from_secs(4)).await;
    ui.act(cx, |w, _| assert!(w.try_find("obstacle").is_some()));
    *f.config.lock().unwrap() = good;
    ui.until(cx, |w, _| rows(w) == ["a.md"]).await;
}

#[gpui_kit::test]
async fn narrow_windows_show_one_pane(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.md", "正文");
    let ui = f.window(cx, 420.);
    ui.until(cx, |w, _| row(w, "a.md").is_some()).await;
    let fits = |w: &Window| {
        for e in w.elements().iter().filter(|e| e.visible()) {
            let right: Pixels = e.bounds().right();
            assert!(right <= px(420.5), "{:?} 超出窗口：{right:?}", e.path());
        }
    };
    ui.act(cx, |w, _| {
        fits(w);
        assert!(w.try_find("file-title").is_none());
    });
    ui.open(cx, "a.md").await;
    ui.until_shows(cx, "正文").await;
    ui.act(cx, |w, cx| {
        fits(w);
        assert!(w.try_find("file-list").is_none());
        w.press("escape", cx);
    });
    ui.until(cx, |w, _| w.try_find("file-list").is_some()).await;
}

#[gpui_kit::test]
async fn the_keyboard_reaches_everything(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "select 1");
    f.add("b.sql", "select 2");
    let ui = f.window(cx, 1280.);
    ui.until(cx, |w, _| rows(w).len() == 2).await;
    ui.act(cx, |w, cx| w.press("down", cx));
    ui.until_shows(cx, "select 2").await;
    ui.act(cx, |w, cx| w.press("down", cx));
    ui.until_shows(cx, "select 1").await;
    ui.act(cx, |w, cx| {
        assert_eq!(w.find("file-list").focused(), Some(true));
        // 进入正文后，Tab 能出来，不会困在编辑器里。
        w.press("enter", cx);
        assert_eq!(w.find("file-list").focused(), Some(false));
        let left = (0..30).any(|_| {
            w.press("tab", cx);
            w.find("file-list").focused() == Some(true)
        });
        assert!(left, "Tab 走不回列表");
        assert_eq!(ui.shown(cx).as_deref(), Some("select 1"), "Tab 不能改动内容");
        w.press("left", cx);
        assert_eq!(w.find("nav").focused(), Some(true));
        w.press("down", cx);
    });
    ui.until(cx, |w, _| label(w, "list-title") == "演示客户").await;
}

#[test]
fn icons_come_from_the_bundle() {
    use gpui_kit::AssetSource as _;
    assert!(assets::AppAssets.load("icons/search.svg").unwrap().is_some());
}

#[gpui_kit::test]
async fn leaving_a_file_releases_its_editor(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "select 1");
    f.add("b.md", "文档");
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.sql").await;
    ui.until_shows(cx, "select 1").await;
    let editor = cx.update(|cx| ui.shell.read(cx).preview.read(cx).editor().unwrap().downgrade());
    ui.open(cx, "b.md").await;
    ui.until_shows(cx, "文档").await;
    ui.until(cx, |_, _| editor.upgrade().is_none()).await;
}

#[gpui_kit::test]
async fn slow_wrapping_is_dropped_before_it_repeats(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let text = "2026-12-22 INFO 虚构日志\n".repeat(16_000);
    assert!(text.len() > 400 << 10 && text.len() < 5 << 20);
    let file = f.add("大.log", &text);
    let ui = f.window(cx, 1280.);
    ui.open(cx, "大.log").await;
    ui.until_shows(cx, "虚构日志").await;
    let wraps = |cx: &App| ui.shell.read(cx).preview.read(cx).wraps();
    ui.act(cx, |_, cx| assert!(!wraps(cx)));

    // 窗口变宽窄。
    ui.act(cx, |w, cx| w.click("wrap", cx));
    ui.until(cx, |w, cx| wraps(cx) && w.try_find("notes").is_none()).await;
    cx.simulate_window_resize(ui.handle, size(px(1100.), px(800.)));
    ui.until(cx, |w, cx| !wraps(cx) && label(w, "notes").contains("已先关闭自动换行")).await;

    // 文件被别人更新。
    ui.act(cx, |w, cx| w.click("wrap", cx));
    ui.until(cx, |w, cx| wraps(cx) && w.try_find("notes").is_none()).await;
    fs::write(&file.path, format!("{text}新的一行\n")).unwrap();
    ui.refresh(cx);
    ui.until_shows(cx, "新的一行").await;
    ui.act(cx, |w, cx| assert!(!wraps(cx) && label(w, "notes").contains("已先关闭自动换行")));
}

/// 小文件开着换行时，被别人改成大文件，也不能自己去排几十秒。
#[gpui_kit::test]
async fn wrapping_is_dropped_when_a_small_file_grows(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let line = "2026-12-22 INFO 虚构日志\n";
    let file = f.add("长大.log", &line.repeat(10_000));
    let ui = f.window(cx, 1280.);
    ui.open(cx, "长大.log").await;
    ui.until_shows(cx, "虚构日志").await;
    let wraps = |cx: &App| ui.shell.read(cx).preview.read(cx).wraps();
    ui.act(cx, |w, cx| {
        assert!(!wraps(cx));
        w.click("wrap", cx);
    });
    ui.until(cx, |_, cx| wraps(cx)).await;
    // 还是小文件时，更新后照旧换行。
    fs::write(&file.path, format!("{}小改\n", line.repeat(10_000))).unwrap();
    ui.refresh(cx);
    ui.until_shows(cx, "小改").await;
    ui.act(cx, |_, cx| assert!(wraps(cx)));

    fs::write(&file.path, format!("{}变大了\n", line.repeat(20_000))).unwrap();
    ui.refresh(cx);
    ui.until_shows(cx, "变大了").await;
    ui.act(cx, |w, cx| assert!(!wraps(cx) && label(w, "notes").contains("已先关闭自动换行")));
}

fn png(width: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(width, 1).write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

#[gpui_kit::test]
async fn images_in_documents_follow_the_disk(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.md", "![](%E5%9B%BE%201.png)\n\n![](大图.png)\n\n正文末尾\n");
    let folder = f.base.join("store/演示客户/报表/日报/工作文档");
    let (small, large) = (folder.join("图 1.png"), folder.join("大图.png"));
    fs::write(&small, png(3)).unwrap();
    fs::write(&large, png(9000)).unwrap();
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.md").await;
    ui.until_shows(cx, "正文末尾").await;
    let width = |path: &std::path::Path, cx: &mut App| {
        ui.shell.read(cx).preview.clone().update(cx, |p, cx| p.inline_width(path, cx))
    };
    // `%20` 能认出来；太大的不显示，并说明是哪张。
    ui.until(cx, |_, cx| width(&small, cx) == Some(3)).await;
    ui.until(cx, |w, _| label(w, "notes").contains("大图.png")).await;
    ui.act(cx, |_, cx| assert_eq!(ui.shell.read(cx).preview.read(cx).images(), std::slice::from_ref(&small)));

    // 图片换了内容，文档没动，也要跟着变。
    fs::write(&small, png(5)).unwrap();
    fs::write(&large, png(7)).unwrap();
    ui.refresh(cx);
    ui.until(cx, |_, cx| width(&small, cx) == Some(5) && width(&large, cx) == Some(7)).await;
    ui.until(cx, |w, _| w.try_find("notes").is_none()).await;
}

#[gpui_kit::test]
async fn unrecognised_text_can_be_decoded_by_hand(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let path = f.add("旧.txt", "占位").path;
    fs::write(&path, "report 焦率".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>()).unwrap();
    let ui = f.window(cx, 1280.);
    ui.open(cx, "旧.txt").await;
    ui.until_shows(cx, "选一种编码").await;
    ui.act(cx, |w, cx| {
        assert!(w.try_find("encoding").is_some());
        let preview = ui.shell.read(cx).preview.clone();
        preview.update(cx, |p, cx| p.set_encoding(Some("UTF-16LE"), w, cx));
    });
    ui.until_shows(cx, "report 焦率").await;
}

/// 正在看的文件没了之后，窄窗口里点“返回”或按 Esc 都能回到列表。
#[gpui_kit::test]
async fn a_vanished_file_leaves_a_way_back(cx: &mut TestAppContext) {
    for by_key in [false, true] {
        let f = Fixture::new();
        f.add("a.sql", "select 1");
        let file = f.add("b.sql", "select 2");
        let ui = f.window(cx, 420.);
        ui.open(cx, "b.sql").await;
        ui.until_shows(cx, "select 2").await;
        fs::remove_file(&file.path).unwrap();
        ui.refresh(cx);
        ui.until(cx, |w, _| w.try_find("gone").is_some()).await;
        ui.act(cx, |w, cx| {
            assert!(w.try_find("file-list").is_none());
            if by_key { w.press("escape", cx) } else { w.click("back", cx) }
        });
        ui.until(cx, |w, _| rows(w) == ["a.sql"]).await;
        ui.act(cx, |w, _| assert_eq!(w.find("file-list").focused(), Some(true)));
    }

    // 宽窗口里焦点原来在正文中，正文没了之后快捷键仍然有效。
    let f = Fixture::new();
    f.add("a.sql", "select 1");
    let file = f.add("b.sql", "select 2");
    let ui = f.window(cx, 1280.);
    ui.open(cx, "b.sql").await;
    ui.until_shows(cx, "select 2").await;
    ui.act(cx, |w, cx| w.press("enter", cx));
    fs::remove_file(&file.path).unwrap();
    ui.refresh(cx);
    ui.until(cx, |w, _| w.try_find("gone").is_some()).await;
    ui.act(cx, |w, cx| {
        assert!(w.try_find("back").is_none());
        w.press("down", cx);
    });
    ui.until_shows(cx, "select 1").await;
}

#[gpui_kit::test]
async fn an_unreadable_task_is_named_and_explained(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.md", "正文");
    let other = NewFile { task: Some("周报".into()), name: Some("b.md".into()), ..NewFile::default() };
    f.agent().add(Input::Reader(&mut "周".as_bytes()), &other).unwrap();
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.md").await;
    ui.until_shows(cx, "正文").await;

    let record = f.base.join("store/演示客户/报表/日报/.meta.json");
    let good = fs::read_to_string(&record).unwrap();
    fs::write(&record, r#"{ "format": 2 }"#).unwrap();
    ui.refresh(cx);
    let explained = |text: String| text.contains("演示客户/报表/日报") && text.contains("更新版本");
    ui.until(cx, |w, _| rows(w) == ["b.md"]).await;
    ui.act(cx, |w, _| {
        assert!(explained(label(w, "notices")), "{}", label(w, "notices"));
        // 不说成被删除了。
        assert!(explained(label(w, "gone")), "{}", label(w, "gone"));
    });
    // 点到那个任务，说明原因，而不是“还没有文件”。
    // 期间不去别处看，修好后自动接着看原来的文件。
    fs::write(&record, &good).unwrap();
    ui.refresh(cx);
    ui.until_shows(cx, "正文").await;
    ui.act(cx, |w, _| assert!(w.try_find("gone").is_none()));
    fs::write(&record, r#"{ "format": 2 }"#).unwrap();
    ui.refresh(cx);
    ui.until(cx, |w, _| w.try_find("gone").is_some()).await;

    let place = Place::Task(satchel_core::ProjectName::new("演示客户", "报表").unwrap(), "日报".into());
    ui.act(cx, |w, cx| ui.shell.update(cx, |s, cx| s.go(place, w, cx)));
    ui.until(cx, |w, _| explained(label(w, "no-rows"))).await;

    fs::write(&record, good).unwrap();
    ui.refresh(cx);
    ui.until(cx, |w, _| rows(w) == ["a.md"]).await;
}

/// 最小的 1×1 PNG。
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89\0\0\0\rIDATx\x9cc\xf8\xcf\xc0\xf0\x1f\0\x05\0\x01\xff\x89\x99=\x1d\0\0\0\0IEND\xaeB`\x82";

#[gpui_kit::test]
async fn documents_only_show_images_of_their_own_project(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let put = |rel: &str, bytes: &[u8]| {
        let path = f.base.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    };
    let beside = put("store/演示客户/报表/日报/输入资料/图.png", PNG);
    let near = put("store/演示客户/报表/日报/工作文档/图.png", PNG);
    put("store/演示客户/别的项目/日报/机密.png", PNG);
    put("外面.png", PNG);
    std::os::unix::fs::symlink(f.base.join("外面.png"), near.with_file_name("链接.png")).unwrap();
    // SVG 能再引用任意位置的图片，伪装成 PNG 也不行。
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><image href="/外面.png"/></svg>"#;
    put("store/演示客户/报表/日报/工作文档/图.svg", svg.as_bytes());
    put("store/演示客户/报表/日报/工作文档/伪装.png", svg.as_bytes());
    let links = [
        "图.png",
        "../输入资料/图.png",
        "../../../别的项目/日报/机密.png",
        "../../../../../外面.png",
        "链接.png",
        "图.svg",
        "伪装.png",
        "https://example.invalid/a.png",
    ];
    let mut text: String = links.map(|link| format!("![说明]({link})\n\n")).concat();
    // 内嵌的 HTML 写法走的是同一条路。
    text += "<img src=\"../../../../../外面.png\">\n\n正文末尾\n";
    f.add("a.md", &text);
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.md").await;
    ui.until_shows(cx, "正文末尾").await;
    let mut allowed = vec![near, beside];
    allowed.sort();
    ui.until(cx, |_, cx| ui.shell.read(cx).preview.read(cx).images().len() >= 2).await;
    ui.act(cx, |_, cx| assert_eq!(ui.shell.read(cx).preview.read(cx).images(), allowed));
}

#[gpui_kit::test]
async fn find_recounts_when_the_document_changes(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let file = f.add("a.md", "焦率 焦率\n");
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.md").await;
    ui.until_shows(cx, "焦率").await;
    ui.act(cx, |w, cx| {
        w.press("ctrl-f", cx);
        w.input("焦率", cx);
    });
    ui.until(cx, |w, _| label(w, "find-count") == "1 / 2").await;
    // 变长、变短、长度不变，都要重新数。
    for (text, expected) in [
        ("焦率 焦率\n\n新增：焦率、焦率、焦率\n", "1 / 5"),
        ("焦率 产量\n\n新增：产量、焦率、焦率\n", "1 / 3"),
        ("焦率\n", "1 / 1"),
        ("没有了，写得长一些\n", "没有找到"),
    ] {
        fs::write(&file.path, text).unwrap();
        ui.refresh(cx);
        ui.until(cx, |w, _| label(w, "find-count") == expected).await;
    }
}

#[gpui_kit::test]
async fn find_recounts_after_changing_the_encoding(cx: &mut TestAppContext) {
    let f = Fixture::new();
    // “焦率 焦率 rate”的 GBK 写法；按 Big5 解出来的不是这几个字。
    let gbk = b"\xbd\xb9\xc2\xca \xbd\xb9\xc2\xca rate\n";
    let path = f.add("a.md", "占位").path;
    fs::write(&path, gbk).unwrap();
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.md").await;
    ui.until_shows(cx, "焦率 焦率").await;
    ui.act(cx, |w, cx| {
        w.press("ctrl-f", cx);
        w.input("焦率", cx);
    });
    ui.until(cx, |w, _| label(w, "find-count") == "1 / 2").await;
    let preview = cx.update(|cx| ui.shell.read(cx).preview.clone());
    for (encoding, expected) in
        [(Some("Big5"), "没有找到"), (Some("GBK"), "1 / 2"), (Some("UTF-8"), "没有找到"), (None, "1 / 2")]
    {
        ui.act(cx, |w, cx| preview.update(cx, |p, cx| p.set_encoding(encoding, w, cx)));
        ui.until(cx, |w, _| label(w, "find-count") == expected).await;
    }
}

/// 表格按单元格查，跨逗号的内容要到源码里查；中间的内容也得查得到。
#[gpui_kit::test]
async fn large_csv_source_can_be_searched_in_full(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let half = "2026-12-22,测试站点,398.2\n".repeat(100_000);
    let text = format!("日期,站点,焦率\n{half}2026-12-23,正中间,1\n{half}");
    assert!(text.len() > 5 << 20);
    f.add("大.csv", &text);
    let ui = f.window(cx, 1280.);
    ui.open(cx, "大.csv").await;
    ui.until_shows(cx, "2026-12-22").await;
    ui.act(cx, |w, cx| w.click("source", cx));
    ui.until(cx, |_, cx| ui.shell.read(cx).preview.read(cx).editor().is_some()).await;
    ui.act(cx, |w, cx| {
        assert!(w.try_find("notes").is_none());
        // 换行要在界面线程排几十秒，不给这个按钮。
        assert!(w.try_find("wrap").is_none());
        w.press("ctrl-f", cx);
        w.input("23,正中间", cx);
    });
    ui.until(cx, |w, _| label(w, "find-count") == "1 / 1").await;
}

/// 不换行的长行里，跳到屏幕外的匹配时左右也要滚到位。
#[gpui_kit::test]
async fn find_scrolls_sideways_too(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let filler = format!("{}\n", "a,".repeat(1500));
    let text = format!("{f}{}mark\n{}mark{f}{}", "a,".repeat(1200), filler.repeat(150), filler.repeat(150), f = filler);
    f.add("宽.log", &text);
    let ui = f.window(cx, 1280.);
    ui.open(cx, "宽.log").await;
    ui.until_shows(cx, "mark").await;
    let x = |cx: &App| ui.shell.read(cx).preview.read(cx).editor().unwrap().read(cx).scroll_offset().x;
    ui.act(cx, |w, cx| {
        w.press("ctrl-f", cx);
        w.input("mark", cx);
    });
    ui.until(cx, |w, cx| label(w, "find-count") == "1 / 2" && x(cx) < px(-5000.)).await;
    ui.act(cx, |w, cx| w.press("f3", cx));
    ui.until(cx, |w, cx| label(w, "find-count") == "2 / 2" && x(cx) > px(-200.)).await;
    ui.act(cx, |w, cx| w.press("shift-f3", cx));
    ui.until(cx, |w, cx| label(w, "find-count") == "1 / 2" && x(cx) < px(-5000.)).await;
}

// ---- 改动 ----

impl Fixture {
    fn disk(&self, rel: &str) -> PathBuf {
        self.base.join("store/演示客户/报表/日报").join(rel)
    }

    fn human(&self) -> Satchel {
        self.open(Caller::human(), None)
    }

    fn versions(&self, file: &FileInfo) -> Vec<String> {
        let target = history::target(file);
        let all = self.human().versions(&target).unwrap().versions;
        let read = |n| self.human().read(&target, Some(n)).unwrap().bytes().unwrap().0;
        all.into_iter().map(|v| String::from_utf8(read(v.n)).unwrap()).collect()
    }
}

impl Ui {
    /// 打开文件并开始编辑，光标在最前面。
    async fn edit(&self, cx: &mut TestAppContext, name: &str) {
        self.open(cx, name).await;
        self.until(cx, |_, cx| self.shown(cx).is_some()).await;
        self.act(cx, |w, cx| w.click("edit", cx));
        self.until(cx, |_, cx| self.editing(cx)).await;
    }

    fn editing(&self, cx: &App) -> bool {
        self.shell.read(cx).preview.read(cx).editing()
    }

    fn press(&self, cx: &mut TestAppContext, key: &str) {
        self.act(cx, |w, cx| w.press(key, cx));
    }

    fn input(&self, cx: &mut TestAppContext, text: &str) {
        self.act(cx, |w, cx| w.input(text, cx));
    }

    async fn click(&self, cx: &mut TestAppContext, id: &'static str) {
        self.until(cx, |w, _| w.try_find(id).is_some()).await;
        self.act(cx, |w, cx| w.click(id, cx));
    }

    async fn until_says(&self, cx: &mut TestAppContext, text: &str) {
        self.until(cx, |w, _| label(w, "toast").contains(text)).await;
    }

    async fn until_no_dialog(&self, cx: &mut TestAppContext) {
        // 退场动画放完才算关掉。
        self.until(cx, |w, cx| !w.has_active_dialog(cx) && w.find_all("dialog").is_empty()).await;
    }

    /// 清空一个输入框再填。
    fn fill(&self, cx: &mut TestAppContext, id: impl Into<gpui_kit::ElementId>, text: &str) {
        self.act(cx, |w, cx| {
            w.click(id, cx);
            w.press("ctrl-a", cx);
            w.input(text, cx);
        });
    }

    fn drop_files(&self, cx: &mut TestAppContext, paths: &[PathBuf]) {
        let paths = ExternalPaths(paths.iter().cloned().collect());
        // 宽窄窗口里都落在表单上。
        let x = self.act(cx, |w, _| w.viewport_size().width * 0.5);
        let position = Point { x, y: px(200.) };
        // 真实的拖放是先后几个事件。
        for event in [FileDropEvent::Entered { position, paths }, FileDropEvent::Submit { position }] {
            self.act(cx, |w, cx| _ = w.dispatch_event(PlatformInput::FileDrop(event), cx));
        }
    }
}

#[gpui_kit::test]
async fn edits_change_only_what_was_touched(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let text = "\u{feff}select 1;\r\n\tselect 2;\r\n末尾";
    let file = f.add("a.sql", text);
    let ui = f.window(cx, 1280.);
    ui.edit(cx, "a.sql").await;
    ui.press(cx, "ctrl-s");
    ui.until(cx, |_, cx| !ui.editing(cx)).await;
    assert!(f.versions(&file).is_empty(), "没有改动不产生版本");

    ui.edit(cx, "a.sql").await;
    ui.input(cx, "(");
    ui.press(cx, "enter");
    ui.act(cx, |w, _| assert_eq!(label(w, "edit-state"), "有未保存的修改"));
    // 退格把两行合成一行，再分开，换行符还是原来的。
    ui.press(cx, "backspace");
    ui.press(cx, "enter");
    ui.press(cx, "ctrl-s");
    ui.until_says(cx, "已保存，修改前的内容留作第 1 版").await;
    let expected = "\u{feff}(\r\nselect 1;\r\n\tselect 2;\r\n末尾";
    assert_eq!(fs::read_to_string(&file.path).unwrap(), expected);
    assert_eq!(f.versions(&file), [text]);

    ui.click(cx, "undo").await;
    ui.until_says(cx, "已撤销").await;
    assert_eq!(fs::read_to_string(&file.path).unwrap(), text);
    assert_eq!(f.versions(&file), [text, expected]);

    // 删掉原来的换行再敲回来，不算改动。
    ui.until_shows(cx, "select 1;").await;
    ui.edit(cx, "a.sql").await;
    ui.press(cx, "end");
    ui.press(cx, "delete");
    ui.act(cx, |_, cx| assert!(ui.shown(cx).unwrap().starts_with("select 1;\tselect 2;"), "{:?}", ui.shown(cx)));
    ui.press(cx, "enter");
    ui.press(cx, "ctrl-s");
    ui.until(cx, |_, cx| !ui.editing(cx)).await;
    assert_eq!(fs::read_to_string(&file.path).unwrap(), text);
    assert_eq!(f.versions(&file).len(), 2);
}

#[gpui_kit::test]
async fn some_texts_are_read_only(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.log", "日志");
    f.add("大.sql", &"select 1;\n".repeat(600_000));
    fs::write(f.add("gbk.sql", "占位").path, b"\xbd\xb9\xc2\xca").unwrap();
    f.add("长行.sql", &"a".repeat(20_000));
    let ui = f.window(cx, 1280.);
    for (name, shows) in [("a.log", "日志"), ("大.sql", "select"), ("gbk.sql", "焦率"), ("长行.sql", "aaa")] {
        ui.open(cx, name).await;
        ui.until_shows(cx, shows).await;
        // 按钮不能点；就算走到了载入那一步也会拒绝。
        ui.act(cx, |w, cx| w.click("edit", cx));
        cx.executor().timer(Duration::from_millis(100)).await;
        ui.act(cx, |w, cx| ui.shell.read(cx).preview.clone().update(cx, |p, cx| p.start_edit(w, cx)));
        ui.until(cx, |w, _| label(w, "notes").contains("不能在这里修改")).await;
        ui.act(cx, |_, cx| assert!(!ui.editing(cx), "{name}"));
    }
}

#[gpui_kit::test]
async fn a_blank_file_can_be_written(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.log", "日志");
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.log").await;
    ui.press(cx, "ctrl-n");
    ui.click(cx, "blank-md").await;
    // 名字已经选中，直接输入就是改名。
    ui.press(cx, "ctrl-a");
    ui.input(cx, "说明.md");
    ui.press(cx, "enter");
    ui.until(cx, |_, cx| ui.editing(cx)).await;
    ui.until_no_dialog(cx).await;
    ui.act(cx, |w, cx| ui.shell.read(cx).preview.clone().update(cx, |p, cx| p.focus_body(w, cx)));
    ui.input(cx, "正文");
    ui.press(cx, "ctrl-s");
    ui.until_says(cx, "已保存").await;
    assert_eq!(fs::read_to_string(f.disk("工作文档/说明.md")).unwrap(), "正文");
}

#[gpui_kit::test]
async fn unsaved_edits_are_never_lost_silently(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    f.add("b.sql", "二");
    let ui = f.window(cx, 1280.);
    let on_disk = || fs::read_to_string(&a.path).unwrap();
    // 切换文件：取消、不保存、保存。
    for (choice, then, disk) in [("ask-cancel", "改一", "一"), ("ask-discard", "二", "一"), ("ask-save", "二", "改一")]
    {
        if !cx.update(|cx| ui.editing(cx)) {
            ui.edit(cx, "a.sql").await;
            ui.input(cx, "改");
        }
        ui.open(cx, "b.sql").await;
        ui.click(cx, choice).await;
        ui.until_shows(cx, then).await;
        ui.until_no_dialog(cx).await;
        assert_eq!(on_disk(), disk, "{choice}");
        if choice == "ask-cancel" {
            // 接着打字，仍然进编辑器。
            ui.input(cx, "x");
            ui.press(cx, "backspace");
            ui.act(cx, |_, cx| assert!(ui.editing(cx) && ui.shown(cx).as_deref() == Some("改一")));
        }
    }

    // 换到别的位置不打断，修改还在。
    ui.edit(cx, "a.sql").await;
    ui.input(cx, "再");
    ui.act(cx, |w, cx| ui.shell.update(cx, |s, cx| s.go(Place::Client("演示客户".into()), w, cx)));
    ui.act(cx, |w, cx| assert!(ui.editing(cx) && !w.has_active_dialog(cx)));

    // 关窗口。
    let close = |cx: &mut TestAppContext| gpui_kit::VisualTestContext::from_window(ui.handle, cx).simulate_close();
    assert!(!close(cx));
    // 再点一次关闭，不会叠出第二个对话框。
    assert!(!close(cx));
    ui.press(cx, "escape");
    ui.until_no_dialog(cx).await;
    ui.act(cx, |_, cx| assert_eq!(ui.shown(cx).as_deref(), Some("再改一")));
    assert!(!close(cx));
    ui.click(cx, "ask-save").await;
    let closed = |cx: &mut TestAppContext| cx.update(|cx| cx.windows().is_empty());
    for _ in 0..100 {
        if closed(cx) {
            break;
        }
        cx.executor().timer(Duration::from_millis(20)).await;
    }
    assert!(closed(cx));
    assert_eq!(on_disk(), "再改一");
}

#[gpui_kit::test]
async fn discarding_closes_the_window(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    let ui = f.window(cx, 1280.);
    ui.edit(cx, "a.sql").await;
    ui.input(cx, "改");
    assert!(!gpui_kit::VisualTestContext::from_window(ui.handle, cx).simulate_close());
    ui.click(cx, "ask-discard").await;
    for _ in 0..100 {
        cx.executor().timer(Duration::from_millis(20)).await;
        if cx.update(|cx| cx.windows().is_empty()) {
            assert_eq!(fs::read_to_string(&a.path).unwrap(), "一");
            return;
        }
    }
    panic!("窗口没有关闭");
}

/// 拼音还没上屏时不能写进文件，也不能当作没有修改。
#[gpui_kit::test]
async fn text_being_composed_is_not_saved(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    f.add("b.sql", "二");
    let ui = f.window(cx, 1280.);
    ui.edit(cx, "a.sql").await;
    let compose = |cx: &mut TestAppContext, text: &str, commit: bool| {
        ui.act(cx, |w, cx| {
            let editor = ui.shell.read(cx).preview.read(cx).editor().unwrap();
            let handler = ElementInputHandler::new(Bounds::default(), editor);
            let mut ime = TestInput::new(handler, w);
            if commit { ime.commit_text(text, cx) } else { ime.compose_text(None, text, None, cx) }
        });
    };
    compose(cx, "jiao", false);
    ui.press(cx, "ctrl-s");
    ui.until(cx, |w, _| label(w, "notes").contains("没上屏")).await;
    ui.open(cx, "b.sql").await;
    ui.click(cx, "ask-save").await;
    ui.until_no_dialog(cx).await;
    ui.act(cx, |_, cx| assert!(ui.editing(cx) && ui.shown(cx).as_deref() == Some("jiao一")));
    assert_eq!(fs::read_to_string(&a.path).unwrap(), "一");
    compose(cx, "焦", true);
    ui.press(cx, "ctrl-s");
    ui.until_says(cx, "已保存").await;
    assert_eq!(fs::read_to_string(&a.path).unwrap(), "焦一");
}

#[gpui_kit::test]
async fn changes_by_others_do_not_collide_with_edits(cx: &mut TestAppContext) {
    for mine in [true, false] {
        for noticed in [true, false] {
            let f = Fixture::new();
            let a = f.add("a.sql", "一");
            let ui = f.window(cx, 1280.);
            ui.edit(cx, "a.sql").await;
            ui.input(cx, "我的");
            f.agent().write(&history::target(&a), Input::Reader(&mut "别人的".as_bytes())).unwrap();
            // 界面可能已经扫描到，也可能还没有。
            if noticed {
                ui.refresh(cx);
                ui.until(cx, |w, _| w.try_find("clash").is_some()).await;
            }
            ui.press(cx, "ctrl-s");
            ui.until(cx, |w, _| label(w, "clash").contains("被别人改过")).await;
            assert_eq!(fs::read_to_string(&a.path).unwrap(), "别人的", "没有直接覆盖");
            ui.click(cx, if mine { "keep-mine" } else { "take-theirs" }).await;
            let (now, old) = if mine { ("我的一", "别人的") } else { ("别人的", "我的一") };
            ui.until(cx, |_, cx| !ui.editing(cx) && ui.shown(cx).as_deref() == Some(now)).await;
            assert_eq!(fs::read_to_string(&a.path).unwrap(), now);
            assert_eq!(f.versions(&a), ["一", old]);
        }
    }
}

#[gpui_kit::test]
async fn an_untouched_editor_follows_the_disk(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    let ui = f.window(cx, 1280.);
    ui.edit(cx, "a.sql").await;
    fs::write(&a.path, "外部改的").unwrap();
    ui.refresh(cx);
    ui.until_shows(cx, "外部改的").await;
    ui.act(cx, |w, cx| assert!(ui.editing(cx) && w.try_find("clash").is_none()));
}

#[gpui_kit::test]
async fn edits_survive_the_file_being_deleted(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    let ui = f.window(cx, 1280.);
    ui.edit(cx, "a.sql").await;
    ui.input(cx, "改");
    f.agent().delete(&history::target(&a)).unwrap();
    ui.refresh(cx);
    ui.until(cx, |w, _| label(w, "clash").contains("看不到了")).await;
    ui.act(cx, |_, cx| assert_eq!(ui.shown(cx).as_deref(), Some("改一")));
    ui.click(cx, "store-again").await;
    ui.until_says(cx, "已保存").await;
    ui.until(cx, |w, cx| rows(w) == ["a.sql"] && ui.shown(cx).as_deref() == Some("改一")).await;
    assert_eq!(fs::read_to_string(&a.path).unwrap(), "改一");
    // 是从回收站恢复回来再改的，旧内容仍找得回。
    assert!(f.human().trash(&satchel_core::Scope::All).unwrap().entries.is_empty());
    assert_eq!(f.versions(&a), ["一"]);
}

#[gpui_kit::test]
async fn find_counts_while_editing(cx: &mut TestAppContext) {
    let f = Fixture::new();
    // 每隔 100 行有一处，末尾那处改完之后，当前这一处仍在眼前，不会退回开头。
    let lines = 5;
    f.add("a.sql", &format!("焦率{}", "\n".repeat(100)).repeat(lines));
    let ui = f.window(cx, 1280.);
    ui.edit(cx, "a.sql").await;
    ui.press(cx, "ctrl-f");
    ui.input(cx, "焦率");
    ui.until(cx, |w, _| label(w, "find-count") == "1 / 5").await;
    ui.press(cx, "f3");
    ui.until(cx, |w, _| label(w, "find-count") == "2 / 5").await;
    ui.act(cx, |w, cx| ui.shell.read(cx).preview.clone().update(cx, |p, cx| p.focus_body(w, cx)));
    ui.press(cx, "ctrl-end");
    ui.input(cx, "焦率");
    ui.until(cx, |w, _| label(w, "find-count") == format!("{0} / {0}", lines + 1)).await;
    // Esc 先关查找，再离开编辑。
    ui.press(cx, "escape");
    ui.act(cx, |w, cx| assert!(w.try_find("find-count").is_none() && ui.editing(cx)));
    ui.press(cx, "escape");
    ui.click(cx, "ask-discard").await;
    ui.until(cx, |_, cx| !ui.editing(cx)).await;
}

#[gpui_kit::test]
async fn dropped_files_are_stored_in_the_chosen_task(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("占用.md", "原来的");
    let out = f.base.join("外面");
    fs::create_dir(&out).unwrap();
    let paths = ["一.md", "二.sql", "占用.md"].map(|n| out.join(n));
    for path in &paths {
        fs::write(path, path.file_name().unwrap().as_encoded_bytes()).unwrap();
    }
    let ui = f.window(cx, 1280.);
    ui.until(cx, |w, _| row(w, "占用.md").is_some()).await;
    let task = Place::Task(satchel_core::ProjectName::new("演示客户", "报表").unwrap(), "日报".into());
    ui.act(cx, |w, cx| ui.shell.update(cx, |s, cx| s.go(task, w, cx)));
    let mut all = paths.to_vec();
    all.push(out.clone());
    ui.drop_files(cx, &all);
    // 文件夹和里面的文件一起拖进来，每个只算一次。
    ui.until(cx, |w, _| w.try_find(("item-name", 2_usize)).is_some()).await;
    ui.act(cx, |w, _| assert!(w.try_find(("item-name", 3_usize)).is_none()));
    ui.click(cx, "remove-source").await;
    ui.click(cx, "form-ok").await;
    // 同名的不覆盖，留在表单里等着改名，其余照常存好。
    ui.until(cx, |w, _| label(w, "form-problem").contains("已存入 2 个")).await;
    assert_eq!(fs::read_to_string(f.disk("工作文档/占用.md")).unwrap(), "原来的");
    assert_eq!(fs::read_to_string(f.disk("交付物/二.sql")).unwrap(), "二.sql");
    assert_eq!(paths.each_ref().map(|p| p.exists()), [false, false, true], "只删存好了的");
    ui.fill(cx, ("item-name", 0_usize), "没占用.md");
    ui.press(cx, "enter");
    ui.until_says(cx, "没占用.md").await;
    assert_eq!(fs::read_to_string(f.disk("工作文档/没占用.md")).unwrap(), "占用.md");
    ui.until(cx, |w, _| rows(w).len() == 4).await;
}

#[gpui_kit::test]
async fn files_in_a_repository_can_only_be_copied(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.md", "一");
    let repo = f.base.join("code");
    for dir in [".git/objects", ".git/refs"] {
        fs::create_dir_all(repo.join(dir)).unwrap();
    }
    fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let source = repo.join("说明.md");
    fs::write(&source, "项目里的").unwrap();
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.md").await;
    ui.drop_files(cx, std::slice::from_ref(&source));
    ui.until(cx, |w, _| label(w, "copy-only").contains("git 仓库")).await;
    ui.click(cx, "remove-source").await;
    ui.click(cx, "form-ok").await;
    ui.until_says(cx, "说明.md").await;
    assert_eq!(fs::read_to_string(&source).unwrap(), "项目里的");
    assert_eq!(fs::read_to_string(f.disk("工作文档/说明.md")).unwrap(), "项目里的");
}

#[gpui_kit::test]
async fn screenshots_can_be_pasted(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "select 1");
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.sql").await;
    ui.until_shows(cx, "select 1").await;
    cx.write_to_clipboard(ClipboardItem::new_string("文字".into()));
    // 焦点在列表、在只读的正文里，都要有反应。
    ui.press(cx, "ctrl-v");
    ui.until_says(cx, "剪贴板里没有可存入的图片，可以把文件拖进来").await;
    ui.click(cx, "toast-close").await;
    ui.press(cx, "enter");
    ui.press(cx, "ctrl-v");
    ui.until_says(cx, "剪贴板里没有可存入的图片").await;
    ui.act(cx, |_, cx| assert_eq!(ui.shown(cx).as_deref(), Some("select 1")));

    // 编辑时：文字照常粘贴，图片走新增。
    ui.edit(cx, "a.sql").await;
    ui.press(cx, "ctrl-v");
    ui.act(cx, |_, cx| assert_eq!(ui.shown(cx).as_deref(), Some("文字select 1")));
    cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, PNG.to_vec())));
    ui.press(cx, "ctrl-v");
    ui.click(cx, "form-ok").await;
    ui.until_says(cx, "截图").await;
    let stored: Vec<_> = fs::read_dir(f.disk("输入资料")).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(stored.len(), 1);
    assert_eq!(fs::read(&stored[0]).unwrap(), PNG);
    ui.act(cx, |_, cx| assert_eq!(ui.shown(cx).as_deref(), Some("文字select 1"), "没有打断编辑"));
}

#[gpui_kit::test]
async fn files_can_be_chosen(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "select 1");
    let path = f.base.join("选的.md");
    fs::write(&path, "选的").unwrap();
    let ui = f.window(cx, 1280.);
    // 没有选中文件，也直接选好了唯一的项目。
    ui.until(cx, |w, _| row(w, "a.sql").is_some()).await;
    ui.click(cx, "add").await;
    ui.click(cx, "choose-files").await;
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && options.multiple && !options.directories);
        Some(vec![path.clone()])
    });
    ui.until(cx, |w, _| w.try_find("remove-source").is_some()).await;
    ui.fill(cx, "task", "新任务");
    ui.fill(cx, "tags", "报表，待执行");
    ui.press(cx, "enter");
    ui.until_says(cx, "演示客户 / 报表 / 新任务").await;
    let all = f.human().overview().unwrap().files;
    let stored = all.iter().find(|x| x.name == "选的.md").unwrap();
    assert_eq!((stored.task.as_str(), stored.tags.clone()), ("新任务", vec!["报表".into(), "待执行".into()]));
    assert!(path.exists(), "默认是复制");
    ui.until_shows(cx, "选的").await;
}

#[gpui_kit::test]
async fn files_can_be_moved_and_put_back(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "一");
    f.add("b.sql", "二");
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.sql").await;
    ui.click(cx, "relocate").await;
    ui.fill(cx, "new-name", "b.sql");
    ui.press(cx, "enter");
    ui.until(cx, |w, _| label(w, "form-problem").contains("已经有同名文件")).await;
    // 焦点在“取消”上按回车，是取消，不是保存。
    ui.fill(cx, "new-name", "c.sql");
    ui.act(cx, |w, cx| {
        while w.find("form-cancel").focused() != Some(true) {
            w.press("tab", cx);
        }
        w.press("enter", cx);
    });
    ui.until_no_dialog(cx).await;
    assert!(f.disk("交付物/a.sql").exists() && !f.disk("交付物/c.sql").exists());

    ui.click(cx, "relocate").await;
    ui.fill(cx, "new-name", "c.sql");
    ui.fill(cx, "task", "周报");
    ui.fill(cx, "tags", "改过");
    ui.click(cx, "form-ok").await;
    ui.until_says(cx, "已保存").await;
    let moved = f.base.join("store/演示客户/报表/周报/交付物/c.sql");
    assert!(moved.exists() && !f.disk("交付物/a.sql").exists());
    ui.until(cx, |w, _| row(w, "c.sql").is_some()).await;
    ui.click(cx, "undo").await;
    ui.until_says(cx, "已撤销").await;
    assert!(!moved.exists() && f.disk("交付物/a.sql").exists());
    let files = f.human().overview().unwrap().files;
    assert!(files.iter().all(|x| x.tags.is_empty()));
}

#[gpui_kit::test]
async fn deleted_files_come_back_from_the_trash(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    f.add("b.sql", "二");
    f.add("c.sql", "三");
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.sql").await;
    ui.click(cx, "delete").await;
    ui.until_says(cx, "已移入回收站").await;
    assert!(!a.path.exists());
    ui.click(cx, "undo").await;
    ui.until(cx, |w, cx| row(w, "a.sql").is_some() && ui.shown(cx).as_deref() == Some("一")).await;

    // 列表里按 Delete。
    for name in ["a.sql", "b.sql"] {
        ui.open(cx, name).await;
        ui.press(cx, "delete");
        ui.until(cx, |w, _| row(w, name).is_none()).await;
    }
    f.add("a.sql", "后来的");
    ui.refresh(cx);
    ui.click(cx, "open-trash").await;
    ui.until(cx, |w, _| w.try_find(("trash-row", 1_usize)).is_some()).await;
    // 第 0 行是后删的 b.sql。
    ui.act(cx, |w, cx| w.click(("restore", 0_usize), cx));
    ui.until_says(cx, "“b.sql”已恢复到").await;
    assert!(f.disk("交付物/b.sql").exists());
    ui.until(cx, |w, _| w.try_find(("trash-row", 1_usize)).is_none()).await;
    ui.act(cx, |w, cx| w.click(("restore", 0_usize), cx));
    ui.until(cx, |w, _| w.try_find("name-form").is_some()).await;
    ui.fill(cx, "new-name", "找回.sql");
    ui.press(cx, "enter");
    ui.until_says(cx, "“找回.sql”已恢复到").await;
    assert_eq!(fs::read_to_string(f.disk("交付物/找回.sql")).unwrap(), "一");
    assert_eq!(fs::read_to_string(&a.path).unwrap(), "后来的");
}

#[gpui_kit::test]
async fn purging_needs_a_deliberate_yes(cx: &mut TestAppContext) {
    let f = Fixture::new();
    for name in ["a.sql", "b.sql"] {
        let file = f.add(name, name);
        f.agent().delete(&history::target(&file)).unwrap();
    }
    f.add("c.sql", "三");
    let ui = f.window(cx, 1280.);
    ui.until(cx, |w, _| row(w, "c.sql").is_some()).await;
    ui.click(cx, "open-trash").await;
    let left = || f.human().trash(&satchel_core::Scope::All).unwrap().entries.len();
    for key in ["enter", "escape"] {
        ui.click(cx, "purge").await;
        ui.until(cx, |w, _| label(w, "ask").contains("2 个文件")).await;
        // 一打开就按回车，落在“取消”上。
        ui.press(cx, key);
        ui.until_no_dialog(cx).await;
        assert_eq!(left(), 2);
    }
    ui.click(cx, "purge").await;
    ui.click(cx, "ask-purge").await;
    ui.until_says(cx, "已永久删除 2 个文件").await;
    assert_eq!(left(), 0);
    ui.until(cx, |w, _| w.try_find(("trash-row", 0_usize)).is_none()).await;
}

#[gpui_kit::test]
async fn old_versions_are_compared_restored_and_cleaned(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "v1\n");
    let target = history::target(&a);
    for i in 2..=13 {
        f.agent().write(&target, Input::Reader(&mut format!("v{i}\n").as_bytes())).unwrap();
    }
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.sql").await;
    ui.click(cx, "tab-versions").await;
    let text = |cx: &App| ui.shell.read(cx).preview.read(cx).history()?.read(cx).text(cx);
    ui.until(cx, |_, cx| text(cx).as_deref() == Some("改动")).await;
    ui.click(cx, "version-full").await;
    ui.until(cx, |_, cx| text(cx).as_deref() == Some("v12\n")).await;
    ui.act(cx, |w, cx| w.click(("version", 10_usize), cx));
    ui.until(cx, |_, cx| text(cx).as_deref() == Some("v10\n")).await;
    ui.click(cx, "version-revert").await;
    ui.until_says(cx, "已恢复第 10 版，刚才的内容留作第 13 版").await;
    assert_eq!(fs::read_to_string(&a.path).unwrap(), "v10\n");
    ui.until(cx, |w, _| w.try_find(("version", 13_usize)).is_some()).await;

    // 把全部旧版本改成 100 天前的：超过 10 个的 3 个可以清理。
    let history = f.base.join("store/.versions/files").join(format!("{}.json", a.id));
    let year = jiff::Zoned::now().year().to_string();
    let old =
        fs::read_to_string(&history).unwrap().replace(&format!("\"replaced_at\": \"{year}"), "\"replaced_at\": \"2020");
    fs::write(&history, old).unwrap();
    ui.click(cx, "open-trash").await;
    ui.until(cx, |w, _| label(w, "versions-used").contains("3 个可以清理")).await;
    ui.click(cx, "clean-versions").await;
    ui.until(cx, |w, _| label(w, "ask").contains("1 个文件的 3 个旧版本")).await;
    ui.click(cx, "ask-clean").await;
    ui.until_says(cx, "已删除 3 个旧版本").await;
    assert_eq!(f.versions(&a).len(), 10);
    ui.until(cx, |w, _| label(w, "versions-used").contains("没有可以清理的")).await;
}

#[gpui_kit::test]
async fn dialogs_fit_a_narrow_window(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "一");
    let ui = f.window(cx, 420.);
    ui.open(cx, "a.sql").await;
    ui.until_shows(cx, "一").await;
    let fits = |w: &Window| {
        for e in w.elements().iter().filter(|e| e.visible()) {
            assert!(e.bounds().right() <= px(420.5), "{:?} 超出窗口", e.path());
        }
    };
    ui.act(cx, |w, _| fits(w));
    ui.click(cx, "relocate").await;
    ui.act(cx, |w, _| fits(w));
    ui.press(cx, "escape");
    ui.until_no_dialog(cx).await;
    ui.click(cx, "edit").await;
    ui.until(cx, |_, cx| ui.editing(cx)).await;
    ui.act(cx, |w, _| fits(w));
    ui.click(cx, "back").await;
    ui.click(cx, "add").await;
    ui.act(cx, |w, _| fits(w));
    ui.press(cx, "escape");
    ui.until_no_dialog(cx).await;
    ui.click(cx, "menu").await;
    ui.click(cx, "open-trash").await;
    ui.until(cx, |w, _| w.try_find("trash-page").is_some()).await;
    ui.act(cx, |w, _| fits(w));
    ui.click(cx, "trash-back").await;
    ui.until(cx, |w, _| w.try_find("file-list").is_some()).await;
}

/// 点过的按钮消失以后，快捷键不能跟着失灵。
#[gpui_kit::test]
async fn shortcuts_survive_vanishing_controls(cx: &mut TestAppContext) {
    for width in [1280., 420.] {
        let f = Fixture::new();
        f.add("a.sql", "一");
        let path = f.base.join("外面.md");
        fs::write(&path, "外面").unwrap();
        let ui = f.window(cx, width);
        let opens_form = async |cx: &mut TestAppContext| {
            ui.press(cx, "ctrl-n");
            ui.until(cx, |w, _| w.try_find("add-form").is_some()).await;
            ui.press(cx, "escape");
            ui.until_no_dialog(cx).await;
        };
        // 编辑按钮和保存按钮都会消失。
        ui.open(cx, "a.sql").await;
        ui.until_shows(cx, "一").await;
        ui.click(cx, "edit").await;
        ui.until(cx, |_, cx| ui.editing(cx)).await;
        ui.input(cx, "改");
        ui.click(cx, "edit-save").await;
        ui.until_says(cx, "已保存").await;
        opens_form(cx).await;
        ui.click(cx, "undo").await;
        ui.until_says(cx, "已撤销").await;
        opens_form(cx).await;
        // 从表单里去掉一个文件。
        ui.drop_files(cx, std::slice::from_ref(&path));
        ui.until(cx, |w, _| w.try_find(("item-drop", 0_usize)).is_some()).await;
        ui.act(cx, |w, cx| w.click(("item-drop", 0_usize), cx));
        ui.until(cx, |w, _| w.try_find(("item-drop", 0_usize)).is_none()).await;
        ui.press(cx, "escape");
        ui.until_no_dialog(cx).await;
        // 删除之后，以及在回收站里。
        ui.click(cx, "delete").await;
        ui.until_says(cx, "已移入回收站").await;
        opens_form(cx).await;
        if width < 1000. {
            ui.click(cx, "menu").await;
        }
        ui.click(cx, "open-trash").await;
        ui.until(cx, |w, _| w.try_find(("restore", 0_usize)).is_some()).await;
        opens_form(cx).await;
        ui.act(cx, |w, cx| w.click(("restore", 0_usize), cx));
        ui.until(cx, |w, _| w.try_find(("restore", 0_usize)).is_none()).await;
        opens_form(cx).await;
        ui.press(cx, "escape");
        ui.until(cx, |w, _| w.try_find("trash-page").is_none() && row(w, "a.sql").is_some()).await;
        opens_form(cx).await;
    }
}

/// 给外部软件看的旧版本是只读的副本，再打开一次也不出错。
#[test]
fn exported_versions_are_private_copies() {
    use std::os::unix::fs::PermissionsExt as _;
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    f.agent().write(&history::target(&a), Input::Reader(&mut "二".as_bytes())).unwrap();
    let store = f.store();
    for _ in 0..2 {
        let path = store.export(&a, 1).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "一");
        let mode = |p: &std::path::Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&path), mode(path.parent().unwrap())), (0o400, 0o700));
        assert!(!path.starts_with(&f.base));
    }
    fs::remove_dir_all(store.export(&a, 1).unwrap().parent().unwrap()).unwrap();
}

// ---- 操作还没完成时又做了别的。任务的先后是随机的，所以各跑很多轮，结果都必须对。 ----

impl Ui {
    fn click_file(&self, cx: &mut TestAppContext, name: &str) {
        self.act(cx, |w, cx| {
            let i = row(w, name).unwrap();
            w.click(("row", i), cx);
        });
    }

    fn start_edit(&self, cx: &mut TestAppContext) {
        self.act(cx, |w, cx| self.shell.read(cx).preview.clone().update(cx, |p, cx| p.start_edit(w, cx)));
    }

    /// 改 b 的内容，过一阵之后修改还在，也没有突然离开。
    async fn edits_stay(&self, cx: &mut TestAppContext, name: &str) {
        self.until(cx, |w, cx| {
            !w.has_active_dialog(cx) && self.shell.read(cx).preview.read(cx).file().unwrap().name == name
        })
        .await;
        self.start_edit(cx);
        self.until(cx, |_, cx| self.editing(cx)).await;
        self.input(cx, "后来的");
        cx.executor().timer(Duration::from_millis(500)).await;
        self.act(cx, |_, cx| assert!(self.editing(cx) && self.shown(cx).unwrap().starts_with("后来的")));
    }
}

async fn until_closed(cx: &mut TestAppContext) -> bool {
    for _ in 0..100 {
        if cx.update(|cx| cx.windows().is_empty()) {
            return true;
        }
        cx.executor().timer(Duration::from_millis(20)).await;
    }
    false
}

#[gpui_kit::test(iterations = 25)]
async fn leaving_waits_for_a_save_in_progress(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    f.add("b.sql", "二");
    let ui = f.window(cx, 1280.);
    ui.edit(cx, "a.sql").await;
    ui.input(cx, "改");
    ui.press(cx, "ctrl-s");
    ui.click_file(cx, "b.sql");
    ui.act(cx, |w, cx| assert!(!w.has_active_dialog(cx), "已经在保存，不再问"));
    ui.edits_stay(cx, "b.sql").await;
    assert_eq!(fs::read_to_string(&a.path).unwrap(), "改一");
}

#[gpui_kit::test(iterations = 25)]
async fn leaving_waits_for_the_draft_to_be_kept(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    f.add("b.sql", "二");
    let ui = f.window(cx, 1280.);
    ui.edit(cx, "a.sql").await;
    ui.input(cx, "改");
    f.agent().write(&history::target(&a), Input::Reader(&mut "别人的".as_bytes())).unwrap();
    ui.press(cx, "ctrl-s");
    ui.click(cx, "take-theirs").await;
    ui.click_file(cx, "b.sql");
    ui.edits_stay(cx, "b.sql").await;
    assert_eq!(f.versions(&a), ["一", "改一"]);
}

#[gpui_kit::test(iterations = 25)]
async fn closing_waits_for_a_save_in_progress(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    let ui = f.window(cx, 1280.);
    ui.edit(cx, "a.sql").await;
    ui.input(cx, "改");
    ui.press(cx, "ctrl-s");
    if !gpui_kit::VisualTestContext::from_window(ui.handle, cx).simulate_close() {
        assert!(until_closed(cx).await);
    }
    assert_eq!(fs::read_to_string(&a.path).unwrap(), "改一");
}

/// 没存成就留下，之后再保存成功也不会突然关窗。
#[gpui_kit::test(iterations = 10)]
async fn a_failed_save_cancels_leaving(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    let ui = f.window(cx, 1280.);
    ui.edit(cx, "a.sql").await;
    ui.input(cx, "改");
    f.agent().write(&history::target(&a), Input::Reader(&mut "别人的".as_bytes())).unwrap();
    ui.press(cx, "ctrl-s");
    if ui.act(cx, |_, cx| ui.shell.read(cx).preview.read(cx).saving()) {
        assert!(!gpui_kit::VisualTestContext::from_window(ui.handle, cx).simulate_close());
    }
    ui.click(cx, "keep-mine").await;
    ui.until_says(cx, "已保存").await;
    cx.executor().timer(Duration::from_millis(500)).await;
    ui.act(cx, |_, cx| assert_eq!(ui.shown(cx).as_deref(), Some("改一")));
}

#[gpui_kit::test(iterations = 25)]
async fn typing_while_an_untouched_editor_reloads(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    let ui = f.window(cx, 1280.);
    ui.edit(cx, "a.sql").await;
    fs::write(&a.path, "外部改的").unwrap();
    let fresh = f.human().overview().unwrap().files.remove(0);
    ui.act(cx, |w, cx| ui.shell.read(cx).preview.clone().update(cx, |p, cx| p.show(Some(fresh), w, cx)));
    ui.input(cx, "我打的");
    cx.executor().timer(Duration::from_millis(500)).await;
    ui.act(cx, |w, cx| {
        let text = ui.shown(cx).unwrap();
        assert!(text.starts_with("我打的"), "{text}");
        // 没来得及换成新内容的，要当作冲突。
        assert_eq!(w.try_find("clash").is_some(), text == "我打的一", "{text}");
    });
}

#[gpui_kit::test(iterations = 40)]
async fn typing_while_the_file_is_being_deleted(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.sql").await;
    ui.until_shows(cx, "一").await;
    ui.act(cx, |w, cx| w.click("delete", cx));
    ui.start_edit(cx);
    // 一次只推进一个任务，才能停在删除完成之前。
    for _ in 0..3000 {
        if ui.act(cx, |w, cx| ui.editing(cx) || label(w, "toast").contains("回收站")) {
            break;
        }
        if !cx.executor().tick() {
            cx.executor().advance_clock(Duration::from_millis(5));
        }
    }
    if !cx.update(|cx| ui.editing(cx)) {
        return;
    }
    ui.input(cx, "新打的");
    if ui.act(cx, |_, cx| ui.shown(cx).as_deref() != Some("新打的一")) {
        return;
    }
    ui.until(cx, |w, _| label(w, "clash").contains("看不到了")).await;
    ui.click(cx, "store-again").await;
    ui.until_says(cx, "已保存").await;
    assert_eq!(fs::read_to_string(&a.path).unwrap(), "新打的一");
}

#[gpui_kit::test]
async fn versions_are_listed_afresh(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    let write = |text: &str| f.agent().write(&history::target(&a), Input::Reader(&mut text.as_bytes())).unwrap();
    write("二");
    let ui = f.window(cx, 1280.);
    ui.open(cx, "a.sql").await;
    ui.click(cx, "tab-versions").await;
    ui.until(cx, |w, _| w.try_find(("version", 1_usize)).is_some()).await;
    ui.click(cx, "tab-preview").await;
    ui.click(cx, "edit").await;
    ui.until(cx, |_, cx| ui.editing(cx)).await;
    ui.input(cx, "我的");
    write("别人的");
    ui.refresh(cx);
    ui.click(cx, "take-theirs").await;
    ui.until_says(cx, "你的修改留作第 3 版").await;
    ui.click(cx, "tab-versions").await;
    ui.until(cx, |w, _| w.try_find(("version", 3_usize)).is_some()).await;
}

#[gpui_kit::test]
async fn a_file_renamed_to_a_log_cannot_be_saved(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let a = f.add("a.sql", "一");
    let ui = f.window(cx, 1280.);
    let rename = |name: &str| {
        let to = satchel_core::Destination { name: Some(name.into()), ..Default::default() };
        f.agent().relocate(&history::target(&a), &to).unwrap()
    };
    ui.edit(cx, "a.sql").await;
    ui.input(cx, "改");
    rename("a.log");
    ui.refresh(cx);
    ui.until(cx, |w, _| label(w, "clash").contains("日志只能查看")).await;
    ui.press(cx, "ctrl-s");
    cx.executor().timer(Duration::from_millis(300)).await;
    ui.act(cx, |_, cx| assert_eq!(ui.shown(cx).as_deref(), Some("改一")));
    assert_eq!(fs::read_to_string(f.disk("交付物/a.log")).unwrap(), "一");
    rename("b.sql");
    ui.refresh(cx);
    ui.until(cx, |w, _| w.try_find("clash").is_none()).await;
    ui.press(cx, "ctrl-s");
    ui.until_says(cx, "已保存").await;
    assert_eq!(fs::read_to_string(f.disk("交付物/b.sql")).unwrap(), "改一");
}

#[gpui_kit::test]
async fn storing_again_goes_back_to_the_same_folder(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "一");
    let deep = f.disk("工作文档/子目录/深.sql");
    fs::create_dir_all(deep.parent().unwrap()).unwrap();
    fs::write(&deep, "深").unwrap();
    let ui = f.window(cx, 1280.);
    ui.edit(cx, "深.sql").await;
    ui.input(cx, "改");
    fs::remove_file(&deep).unwrap();
    ui.refresh(cx);
    ui.click(cx, "store-again").await;
    ui.until_says(cx, "已保存").await;
    assert_eq!(fs::read_to_string(&deep).unwrap(), "改深");
}

/// 拖进来的还在检查就点“存入”，不能漏掉。
#[gpui_kit::test(iterations = 25)]
async fn files_still_being_checked_are_not_left_out(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "一");
    let paths = ["一.md", "二.md"].map(|n| f.base.join(n));
    for path in &paths {
        fs::write(path, "新").unwrap();
    }
    let ui = f.window(cx, 1280.);
    ui.until(cx, |w, _| row(w, "a.sql").is_some()).await;
    ui.drop_files(cx, &paths[..1]);
    ui.until(cx, |w, _| w.try_find(("item-drop", 0_usize)).is_some()).await;
    ui.drop_files(cx, &paths[1..]);
    ui.act(cx, |w, cx| w.click("form-ok", cx));
    cx.executor().timer(Duration::from_millis(500)).await;
    if ui.act(cx, |w, cx| w.has_active_dialog(cx)) {
        ui.click(cx, "form-ok").await;
    }
    ui.until_no_dialog(cx).await;
    let stored = f.human().overview().unwrap().files;
    assert!(["一.md", "二.md"].iter().all(|n| stored.iter().any(|x| &x.name == n)));
}

#[path = "tests_manage.rs"]
mod manage;

//! 界面行为的自动测试：无窗口运行，数据都在临时目录里。

use crate::{actions, assets, listing::Place, load::GAP, shell::Shell, store::Store, theme};
use gpui_kit::{
    AnyWindowHandle, App, Bounds, Entity, Pixels, Point, TestAppContext, Window, WindowBounds, WindowOptions,
    prelude::*,
    px, size,
    test::{TestAppContextExt as _, TestQueryExt as _, TestWindowExt as _},
};
use satchel_core::{Caller, Config, Error, FileInfo, Input, NewFile, Permissions, Registration, Satchel};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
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
        let config = self.config.lock().unwrap().clone().unwrap();
        Satchel::with_config(caller, config, &self.base.join("index"), at.map(|d| self.base.join(d)).as_deref())
            .unwrap()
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

    fn window(&self, cx: &mut TestAppContext, width: f32) -> Ui {
        let (config, index) = (self.config.clone(), self.base.join("index"));
        let missing = self.base.join("config/config.toml");
        let open = move || match config.lock().unwrap().clone() {
            Some(config) => Satchel::with_config(Caller::human(), config, &index, None),
            None => Err(Error::ConfigMissing(missing.clone())),
        };
        // 文件系统通知来自别的线程，时机不定；这里不接它，由测试自己发信号。真实的通知在 store.rs 里测。
        let store = Store::new(open, async_channel::bounded(1).0);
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
    let place = Place::Task(satchel_core::ProjectName::new("演示客户", "报表").unwrap(), "日报".into());
    ui.act(cx, |w, cx| ui.shell.update(cx, |s, cx| s.go(place, w, cx)));
    ui.until(cx, |w, _| explained(label(w, "no-rows"))).await;

    fs::write(&record, good).unwrap();
    ui.refresh(cx);
    ui.until(cx, |w, _| rows(w) == ["a.md"]).await;
}

//! 项目登记、设置和第一次使用的界面测试。

use super::*;
use satchel_core::{HookState, ProjectName, Scope, hook_state};
use std::process::Command;

impl Fixture {
    /// 写出配置文件，之后都按它来。
    fn write_config(&self) {
        let text = format!("root = {:?}\n", self.base.join("store"));
        fs::write(self.base.join("config/config.toml"), text).unwrap();
    }

    fn repo(&self, name: &str) -> PathBuf {
        let dir = self.base.join(name);
        fs::create_dir_all(&dir).unwrap();
        assert!(Command::new("git").arg("init").arg("-q").arg(&dir).status().unwrap().success());
        dir
    }

    /// 在这个目录里运行命令行时，属于哪个项目。
    fn owner(&self, dir: &str) -> Option<String> {
        let satchel = self.open(Caller::agent("Pi").unwrap(), Some(dir));
        satchel.status().unwrap().current.map(|p| p.name.to_string())
    }

    fn material(&self) -> BTreeMap<String, Vec<u8>> {
        let files = self.human().overview().unwrap().files;
        files.into_iter().map(|f| (f.name.clone(), fs::read(f.path).unwrap())).collect()
    }
}

impl Ui {
    async fn page(&self, cx: &mut TestAppContext, open: &'static str, page: &'static str) {
        self.click(cx, open).await;
        self.until(cx, |w, _| w.try_find(page).is_some()).await;
    }

    async fn click_nth(&self, cx: &mut TestAppContext, id: &'static str, i: usize) {
        self.until(cx, |w, _| w.try_find((id, i)).is_some()).await;
        self.act(cx, |w, cx| w.click((id, i), cx));
    }

    async fn choose_dir(&self, cx: &mut TestAppContext, id: &'static str, dir: &Path) {
        self.click(cx, id).await;
        cx.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files && !options.multiple);
            Some(vec![dir.to_path_buf()])
        });
        cx.executor().timer(Duration::from_millis(20)).await;
    }
}

#[gpui_kit::test]
async fn projects_are_registered_and_edited(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "一");
    let before = f.material();
    let (repo, more) = (f.repo("工具"), f.repo("更多"));
    fs::create_dir(repo.join("src")).unwrap();
    let ui = f.window(cx, 1280.);
    ui.page(cx, "open-projects", "projects-page").await;

    // 选的是仓库里的子目录，登记的是整个仓库；名称不填就用仓库的。
    ui.click(cx, "register").await;
    ui.choose_dir(cx, "choose-dir", &repo.join("src")).await;
    ui.click(cx, "form-ok").await;
    ui.until_says(cx, "已登记 个人 / 工具").await;
    ui.until_no_dialog(cx).await;
    assert_eq!(f.owner("工具").as_deref(), Some("个人/工具"));
    assert_eq!(hook_state(&repo), HookState::On);

    // 没写名称、目录又同名的，不会悄悄并进已有的项目。
    let same = f.repo("别处/工具");
    ui.click(cx, "register").await;
    ui.fill(cx, "dir", same.to_str().unwrap());
    ui.press(cx, "enter");
    ui.click(cx, "form-ok").await;
    ui.until(cx, |w, _| label(w, "form-problem").contains("“个人 / 工具”已经登记过")).await;
    ui.press(cx, "escape");
    ui.until_no_dialog(cx).await;
    assert_eq!((f.owner("别处/工具"), hook_state(&same)), (None, HookState::Off));

    // 已经有的不会悄悄追加；一个目录只能属于一个项目。
    ui.click(cx, "register").await;
    ui.fill(cx, "client", "演示客户");
    ui.fill(cx, "project-name", "报表");
    ui.fill(cx, "dir", more.to_str().unwrap());
    ui.press(cx, "enter");
    ui.click(cx, "form-ok").await;
    ui.until(cx, |w, _| label(w, "form-problem").contains("已经登记过")).await;
    ui.fill(cx, "project-name", "别的");
    ui.fill(cx, "dir", repo.to_str().unwrap());
    // 填了还没按回车的目录也算数。
    ui.click(cx, "form-ok").await;
    ui.until(cx, |w, _| label(w, "form-problem").contains("已经登记给项目 个人/工具")).await;
    ui.press(cx, "escape");
    ui.until_no_dialog(cx).await;
    assert_eq!((f.owner("更多"), hook_state(&more)), (None, HookState::Off));

    // 改名、换目录：资料不动，命令行按新的登记认。
    ui.click_nth(cx, "project-edit", 1).await;
    ui.click_nth(cx, "dir-drop", 0).await;
    ui.fill(cx, "client", "新客户");
    ui.fill(cx, "project-name", "新报表");
    ui.fill(cx, "dir", more.to_str().unwrap());
    ui.click(cx, "form-ok").await;
    ui.until_says(cx, "已保存 新客户 / 新报表").await;
    assert_eq!((f.owner("code"), f.owner("更多").as_deref()), (None, Some("新客户/新报表")));
    assert_eq!(hook_state(&more), HookState::On);
    assert_eq!(f.material(), before);
    ui.until_no_dialog(cx).await;
    ui.press(cx, "escape");
    ui.until(cx, |w, _| rows(w) == ["a.sql"]).await;
}

#[gpui_kit::test]
async fn unregistering_asks_first_and_can_be_redone(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "一");
    let before = f.material();
    let ui = f.window(cx, 1280.);
    ui.page(cx, "open-projects", "projects-page").await;
    ui.click_nth(cx, "project-remove", 0).await;
    ui.until(cx, |w, _| label(w, "ask").contains("都会留着")).await;
    ui.press(cx, "enter");
    ui.until_no_dialog(cx).await;
    assert!(f.owner("code").is_some(), "一打开就按回车，不会取消登记");

    ui.click_nth(cx, "project-remove", 0).await;
    ui.click(cx, "ask-unregister").await;
    ui.until_says(cx, "已取消登记 演示客户 / 报表").await;
    assert_eq!((f.owner("code"), f.material()), (None, before.clone()));

    // 有资料没登记的列在下面，名称已经填好。
    ui.until_no_dialog(cx).await;
    ui.click_nth(cx, "project-claim", 0).await;
    ui.fill(cx, "dir", f.base.join("code").to_str().unwrap());
    ui.press(cx, "enter");
    ui.press(cx, "enter");
    ui.until_says(cx, "已登记 演示客户 / 报表").await;
    assert_eq!((f.owner("code").as_deref(), f.material()), (Some("演示客户/报表"), before));

    // 登记文件坏了：挪开之后能重新登记。
    fs::write(f.base.join("store/演示客户/报表/.project.json"), "坏了").unwrap();
    ui.refresh(cx);
    ui.click_nth(cx, "broken-remove", 0).await;
    ui.click(cx, "ask-unregister").await;
    ui.until(cx, |w, _| w.try_find(("project-claim", 0_usize)).is_some()).await;
}

#[gpui_kit::test]
async fn the_commit_check_can_be_installed_and_removed(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let repo = f.repo("code");
    let ui = f.window(cx, 1280.);
    ui.page(cx, "open-projects", "projects-page").await;
    let state = |w: &Window| w.try_find(("hook-state", 0_usize)).and_then(|e| e.label().map(str::to_owned));
    ui.until(cx, |w, _| state(w).is_some_and(|s| s.contains("没有装"))).await;
    ui.click_nth(cx, "hook", 0).await;
    ui.until(cx, |w, _| state(w).is_some_and(|s| s.contains("已装好"))).await;
    assert_eq!(hook_state(&repo), HookState::On);
    ui.click_nth(cx, "hook", 0).await;
    ui.until(cx, |w, _| state(w).is_some_and(|s| s.contains("没有装"))).await;
    assert_eq!(hook_state(&repo), HookState::Off);
    fs::remove_dir_all(&repo).unwrap();
    ui.refresh(cx);
    ui.until(cx, |w, _| state(w).is_some_and(|s| s.contains("不在了"))).await;
}

#[gpui_kit::test(iterations = 5)]
async fn each_switch_takes_effect_at_once(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let file = f.add("a.sql", "一");
    f.write_config();
    let ui = f.window(cx, 1280.);
    ui.page(cx, "open-settings", "settings-page").await;
    let now = || f.config_now().unwrap().permissions;
    let target = history::target(&file);
    ui.click(cx, "perm-view").await;
    ui.until_says(cx, "已关闭“查看”").await;
    assert_eq!(now(), Permissions { view: false, ..Permissions::default() });
    assert!(matches!(f.agent().read(&target, None), Err(Error::Denied(_))));
    // 连着点几个，每个都算数，不会互相盖掉。
    for id in ["perm-add", "perm-edit", "perm-delete", "perm-cross", "perm-view"] {
        let settings = ui.act(cx, |_, cx| ui.shell.read(cx).settings.clone());
        ui.until(cx, |_, cx| !settings.read(cx).saving).await;
        ui.click(cx, id).await;
        ui.act(cx, |w, cx| w.click("perm-add", cx));
    }
    ui.until(cx, |_, _| now().view).await;
    assert_eq!(now(), Permissions { add: false, view: true, edit: false, delete: false, cross_project: true });
    f.agent().read(&target, None).unwrap();
    assert!(matches!(f.agent().delete(&target), Err(Error::Denied(_))));
}

#[gpui_kit::test]
async fn the_store_moves_and_the_old_one_is_deleted_on_request(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "一");
    f.add("b.sql", "二");
    f.write_config();
    let before = f.material();
    let (old, new) = (f.base.join("store"), f.base.join("新位置"));
    let ui = f.window(cx, 1280.);
    ui.page(cx, "open-settings", "settings-page").await;
    ui.click(cx, "change-root").await;
    // 不合适的地方说明原因，什么也没动。
    ui.fill(cx, "new-root", new.to_str().unwrap());
    ui.press(cx, "enter");
    ui.until(cx, |w, _| label(w, "form-problem").contains("不存在")).await;
    assert_eq!(f.config_now().unwrap().root, old);
    fs::create_dir(&new).unwrap();
    ui.choose_dir(cx, "choose-root", &new).await;
    ui.click(cx, "form-ok").await;
    ui.until_says(cx, "已换到").await;
    assert_eq!((f.config_now().unwrap().root, f.material()), (new.clone(), before.clone()));
    ui.until_no_dialog(cx).await;
    ui.until(cx, |w, _| label(w, "root") == new.to_str().unwrap()).await;

    ui.click_nth(cx, "old-root-delete", 0).await;
    ui.until(cx, |w, _| label(w, "ask").contains("无法恢复")).await;
    ui.press(cx, "enter");
    ui.until_no_dialog(cx).await;
    assert!(old.exists());
    ui.click_nth(cx, "old-root-delete", 0).await;
    ui.click(cx, "ask-delete-root").await;
    ui.until_says(cx, "已删除旧目录").await;
    assert!(!old.exists());
    ui.until(cx, |w, _| w.try_find(("old-root", 0_usize)).is_none()).await;
    ui.press(cx, "escape");
    ui.until(cx, |w, _| rows(w).len() == 2).await;
    assert_eq!(f.material(), before);
}

/// 复制到一半关窗口，会留下半份没人认得的资料。
#[gpui_kit::test(iterations = 20)]
async fn the_window_stays_open_while_the_store_moves(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "一");
    f.write_config();
    let new = f.base.join("新位置");
    fs::create_dir(&new).unwrap();
    let ui = f.window(cx, 1280.);
    ui.page(cx, "open-settings", "settings-page").await;
    ui.click(cx, "change-root").await;
    ui.fill(cx, "new-root", new.to_str().unwrap());
    ui.click(cx, "form-ok").await;
    ui.press(cx, "escape");
    let moved = f.config_now().unwrap().root == new;
    let closed = gpui_kit::VisualTestContext::from_window(ui.handle, cx).simulate_close();
    assert!(!closed || moved || f.config_now().unwrap().root == new);
    if !closed {
        ui.until_says(cx, "已换到").await;
        assert_eq!(f.material().len(), 1);
    }
}

#[gpui_kit::test]
async fn the_first_run_only_asks_for_a_folder(cx: &mut TestAppContext) {
    let f = Fixture::new();
    *f.config.lock().unwrap() = None;
    let fresh = f.base.join("全新");
    let ui = f.window(cx, 1280.);
    ui.until(cx, |w, _| w.try_find("obstacle").is_some() && w.try_find("new-root").is_some()).await;
    ui.fill(cx, "new-root", fresh.to_str().unwrap());
    // 定时重看时，填到一半的内容还在。
    cx.executor().timer(Duration::from_secs(7)).await;
    ui.click(cx, "form-ok").await;
    ui.until(cx, |w, _| label(w, "form-problem").contains("不存在")).await;
    fs::create_dir(&fresh).unwrap();
    ui.click(cx, "form-ok").await;
    ui.until(cx, |w, _| w.try_find("first-project").is_some()).await;
    assert_eq!(f.config_now().unwrap().root, fresh);
    // 接着就能登记第一个项目。
    ui.click(cx, "first-project").await;
    ui.fill(cx, "dir", f.base.join("code").to_str().unwrap());
    ui.press(cx, "enter");
    ui.click(cx, "form-ok").await;
    ui.until_says(cx, "已登记 个人 / code").await;
}

#[gpui_kit::test]
async fn unsaved_edits_are_asked_about_before_other_pages(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "一");
    let ui = f.window(cx, 1280.);
    ui.edit(cx, "a.sql").await;
    ui.input(cx, "改");
    ui.click(cx, "open-projects").await;
    ui.until(cx, |w, _| label(w, "ask").contains("未保存")).await;
    ui.act(cx, |w, _| assert!(w.try_find("projects-page").is_none()));
    ui.click(cx, "ask-save").await;
    ui.until(cx, |w, _| w.try_find("projects-page").is_some()).await;
    assert_eq!(f.material()["a.sql"], "改一".as_bytes());
}

#[gpui_kit::test]
async fn new_pages_fit_a_narrow_window(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "一");
    f.repo("很长的目录名称".repeat(6).as_str());
    let long = f.base.join("很长的目录名称".repeat(6));
    let name: ProjectName = "演示客户/报表".parse().unwrap();
    f.human().edit_project(&name, &name, &[f.base.join("code"), long]).unwrap();
    f.write_config();
    let ui = f.window(cx, 420.);
    let fits = |w: &Window| {
        for e in w.elements().iter().filter(|e| e.visible()) {
            assert!(e.bounds().right() <= px(420.5), "{:?} 超出窗口", e.path());
        }
    };
    for (open, page, dialog, back) in [
        ("open-projects", "projects-page", "register", "projects-back"),
        ("open-settings", "settings-page", "change-root", "settings-back"),
    ] {
        ui.click(cx, "menu").await;
        ui.page(cx, open, page).await;
        ui.click(cx, dialog).await;
        ui.act(cx, |w, _| fits(w));
        ui.press(cx, "escape");
        ui.until_no_dialog(cx).await;
        ui.act(cx, |w, _| fits(w));
        ui.click(cx, back).await;
        ui.until(cx, |w, _| w.try_find("file-list").is_some()).await;
    }
    assert_eq!(f.human().trash(&Scope::All).unwrap().entries.len(), 0);
}

/// 旧目录的记录坏了，不能连累权限开关。
#[gpui_kit::test]
async fn a_broken_old_root_list_keeps_the_switches(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.add("a.sql", "一");
    f.write_config();
    fs::write(f.base.join("store/.old-roots.json"), "坏了").unwrap();
    let ui = f.window(cx, 1280.);
    ui.page(cx, "open-settings", "settings-page").await;
    ui.until(cx, |w, _| w.try_find("old-roots-problem").is_some()).await;
    ui.click(cx, "perm-view").await;
    ui.until_says(cx, "已关闭“查看”").await;
    assert!(!f.config_now().unwrap().permissions.view);
}

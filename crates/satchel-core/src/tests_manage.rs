//! 项目管理、提交前检查、配置写入和更换存放路径的测试。

use super::*;
use std::{
    collections::BTreeMap,
    process::Command,
    time::{Duration, SystemTime},
};

fn name(text: &str) -> ProjectName {
    text.parse().unwrap()
}

/// 目录里每个文件的内容，跳过登记文件和进程锁。
fn contents(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(d) = pending.pop() {
        for entry in fs::read_dir(d).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if ![".project.json", ".lock"].contains(&entry.file_name().to_str().unwrap()) {
                out.insert(path.strip_prefix(dir).unwrap().to_path_buf(), fs::read(path).unwrap());
            }
        }
    }
    out
}

fn git(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
}

impl Fixture {
    fn edit(&self, from: &str, to: &str, repos: &[&str]) -> Result<Managed> {
        let repos: Vec<PathBuf> = repos.iter().map(|r| self.dir(r)).collect();
        self.human().edit_project(&name(from), &name(to), &repos)
    }

    fn owner(&self, dir: &str) -> Option<String> {
        let satchel = self.open(Caller::agent("Pi").unwrap(), Some(&self.dir(dir))).unwrap();
        satchel.status().unwrap().current.map(|p| p.name.to_string())
    }

    fn write_config(&self, text: &str) {
        fs::write(self.dir("config.toml"), text).unwrap();
    }

    fn config_text(&self) -> String {
        fs::read_to_string(self.dir("config.toml")).unwrap()
    }

    fn at(&self, root: &str) -> Satchel {
        let config = Config {
            path: self.dir("config.toml"),
            root: self.dir(root),
            permissions: self.permissions,
            open_with: Default::default(),
        };
        Satchel::with_config(Caller::human(), config, &self.dir("index"), None).unwrap()
    }
}

#[test]
fn repos_can_be_added_and_dropped_without_touching_files() {
    let f = Fixture::new();
    f.add("a.md", "一");
    fs::create_dir(f.dir("more")).unwrap();
    let before = contents(&f.dir("store/甲方"));
    f.edit("甲方/报表", "甲方/报表", &["code", "more"]).unwrap();
    assert_eq!(f.owner("more").as_deref(), Some("甲方/报表"));
    // 登记给别人的不能要，登记不变。
    assert_eq!(code(f.edit("甲方/报表", "甲方/报表", &["code", "other"])), "already_exists");
    assert_eq!(f.owner("other").as_deref(), Some("乙方/接口"));
    f.edit("甲方/报表", "甲方/报表", &["more"]).unwrap();
    assert_eq!((f.owner("code"), f.owner("more").as_deref()), (None, Some("甲方/报表")));
    // 目录已经不在了，也能留着或去掉。
    fs::remove_dir(f.dir("more")).unwrap();
    f.edit("甲方/报表", "甲方/报表", &["code", "more"]).unwrap();
    f.edit("甲方/报表", "甲方/报表", &["code"]).unwrap();
    assert_eq!(contents(&f.dir("store/甲方")), before);
}

#[test]
fn renaming_a_project_keeps_versions_tags_and_trash() {
    let f = Fixture::new();
    let kept = f.add("a.md", "一");
    f.write("a.md", "二").unwrap();
    f.add("gone.md", "删掉的");
    f.agent().delete(&target("gone.md")).unwrap();
    // 外部删除留下的提示也要跟着改名。
    f.add("lost.md", "外部删掉的");
    fs::remove_file(f.disk("工作文档/lost.md")).unwrap();
    f.human().overview().unwrap();
    let before = contents(&f.dir("store/甲方/报表"));

    f.edit("甲方/报表", "丙方/日报系统", &["code"]).unwrap();
    assert_eq!(contents(&f.dir("store/丙方/日报系统")), before);
    assert!(!f.dir("store/甲方").exists() && !f.dir("store/.rename.json").exists());
    assert_eq!(f.owner("code").as_deref(), Some("丙方/日报系统"));
    let overview = f.human().overview().unwrap();
    let file = overview.files.iter().find(|x| x.name == "a.md").unwrap();
    assert_eq!((&file.id, &file.tags, file.project.as_str()), (&kept.id, &kept.tags, "日报系统"));
    assert_eq!(f.versions("a.md").len(), 1);
    assert_eq!(overview.trash.len(), 2);
    assert!(overview.trash.iter().all(|t| (t.client.as_str(), t.project.as_str()) == ("丙方", "日报系统")));
    assert!(overview.alerts.iter().any(|a| a.path.starts_with("丙方/日报系统/")), "{:?}", overview.alerts);
    for t in &overview.trash {
        f.human().restore(&t.trash_id, None).unwrap();
    }
    assert_eq!(f.names(), ["a.md", "gone.md", "lost.md"]);
}

#[test]
fn an_interrupted_rename_is_finished_or_undone() {
    for step in ["rename-recorded", "project-renamed"] {
        let f = Fixture::new();
        let kept = f.add("a.md", "一");
        f.add("gone.md", "二");
        f.agent().delete(&target("gone.md")).unwrap();
        hook::set(move |s| assert!(s != step, "中断"));
        let killed = catch_unwind(AssertUnwindSafe(|| f.edit("甲方/报表", "丙方/新名", &["code"])));
        hook::clear();
        assert!(killed.is_err());
        let overview = f.human().overview().unwrap();
        let expected = if step == "project-renamed" { ("丙方", "新名") } else { ("甲方", "报表") };
        assert_eq!((overview.files[0].client.as_str(), overview.files[0].project.as_str()), expected);
        assert_eq!(overview.files[0].id, kept.id);
        assert_eq!((overview.trash[0].client.as_str(), overview.trash[0].project.as_str()), expected);
        assert!(!f.dir("store/.rename.json").exists());
        assert_eq!(f.dir("store/丙方").exists(), step == "project-renamed");
        assert!(overview.warnings.is_empty(), "{:?}", overview.warnings);
    }
}

#[test]
fn a_project_is_not_renamed_onto_existing_material() {
    let f = Fixture::new();
    f.add("a.md", "一");
    let before = contents(&f.dir("store"));
    assert_eq!(code(f.edit("甲方/报表", "乙方/接口", &["code"])), "already_exists");
    fs::create_dir_all(f.dir("store/丙方/旧的/任务/工作文档")).unwrap();
    assert_eq!(code(f.edit("甲方/报表", "丙方/旧的", &["code"])), "already_exists");
    for bad in [".x", "a/b", ""] {
        let to = ProjectName { client: "甲方".into(), name: bad.into() };
        assert_eq!(code(f.human().edit_project(&name("甲方/报表"), &to, &[f.dir("code")])), "invalid", "{bad:?}");
    }
    assert_eq!(code(f.edit("甲方/没有", "甲方/别的", &[])), "not_found");
    assert_eq!(contents(&f.dir("store")), before);
    assert_eq!(f.owner("code").as_deref(), Some("甲方/报表"));
}

#[test]
fn unregistering_keeps_material_for_the_user_to_register_again() {
    let f = Fixture::new();
    let kept = f.add("a.md", "一");
    let before = contents(&f.dir("store/甲方"));
    f.human().unregister(&name("甲方/报表")).unwrap();
    assert_eq!(f.owner("code"), None);
    assert_eq!(contents(&f.dir("store/甲方")), before);
    let again = Registration { client: Some("甲方".into()), name: Some("报表".into()), repos: vec![f.dir("code")] };
    assert_eq!(code(f.agent().register(&again)), "permission_denied");
    f.human().register(&again).unwrap();
    assert_eq!(f.human().overview().unwrap().files[0].id, kept.id);
    // 没有资料的不留空目录。
    f.human().unregister(&name("乙方/接口")).unwrap();
    assert!(!f.dir("store/乙方").exists());
    // 读不出来的登记挪到一边，就能重新登记。
    fs::write(f.dir("store/甲方/报表/.project.json"), "坏了").unwrap();
    f.human().unregister(&name("甲方/报表")).unwrap();
    f.human().register(&again).unwrap();
}

#[test]
fn agents_cannot_manage_anything() {
    let f = Fixture::new();
    f.write_config(&format!("root = {:?}\n", f.dir("store")));
    fs::create_dir(f.dir("new")).unwrap();
    let agent = f.agent();
    let p = name("甲方/报表");
    assert_eq!(code(agent.edit_project(&p, &p, &[f.dir("code")])), "permission_denied");
    assert_eq!(code(agent.unregister(&p)), "permission_denied");
    assert_eq!(code(agent.set_permissions(Permissions::default())), "permission_denied");
    assert_eq!(code(agent.change_root(&f.dir("new"), &|_, _| {})), "permission_denied");
    assert_eq!(code(agent.delete_old_root(&f.dir("new"))), "permission_denied");
    assert_eq!(code(agent.set_hook(&f.dir("code"), false)), "permission_denied");
}

// ---- 提交前检查 ----

/// `code/` 变成 git 仓库，已有一次提交，装好了检查。
fn repo() -> (Fixture, PathBuf) {
    let f = Fixture::new();
    let dir = f.dir("code");
    git(&dir, &["init", "-q", "-b", "main"]);
    fs::write(dir.join("旧文档.md"), "早就在仓库里的，有好几行\n第二行\n第三行\n").unwrap();
    git(&dir, &["add", "."]);
    assert!(git(&dir, &["commit", "-qm", "1"]).0);
    f.human().set_hook(&dir, true).unwrap();
    assert_eq!(hook_state(&dir), HookState::On);
    (f, dir)
}

#[test]
fn hook_blocks_new_documents_only() {
    let (_f, dir) = repo();
    let bad = [
        "设计 说明.md",
        "a.LOG",
        "b.log.1",
        "表.xlsx",
        "c.pdf",
        "子/d.docx",
        "引\"号.md",
        "readmex.md",
        "README-需求分析.md",
        "README_v2.md",
        "readme.pdf",
        "LICENSE-评审.docx",
        "模板.xltx",
        "放映.ppsx",
        "流程.drawio",
        "CHANGELOG-评审.md",
    ];
    for file in bad {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "x").unwrap();
        git(&dir, &["add", "-A"]);
        let (ok, said) = git(&dir, &["commit", "-qm", "x"]);
        assert!(!ok && said.contains(file), "{file}: {said}");
        git(&dir, &["rm", "-q", "--cached", "--", file]);
        fs::remove_file(&path).unwrap();
    }
    // 该留在仓库的、改动和改名已有的文档、普通代码：不拦也不提醒。
    fs::create_dir_all(dir.join(".spec-workflow/a")).unwrap();
    fs::create_dir_all(dir.join("子")).unwrap();
    for file in [
        "README.md",
        "子/readme.zh-CN.md",
        "README_en.md",
        "图.dot",
        "LICENSE.md",
        "LICENSE-MIT",
        "CHANGELOG.md",
        "GEMINI.md",
        "AGENTS.md",
        "CLAUDE.md",
        ".spec-workflow/a/b.md",
    ] {
        fs::write(dir.join(file), "x").unwrap();
    }
    fs::write(dir.join("main.rs"), "x").unwrap();
    fs::rename(dir.join("旧文档.md"), dir.join("改名.md")).unwrap();
    git(&dir, &["add", "-A"]);
    assert_eq!(git(&dir, &["commit", "-qm", "x"]), (true, String::new()));
    fs::write(dir.join("改名.md"), "改了").unwrap();
    assert_eq!(git(&dir, &["commit", "-qam", "x"]), (true, String::new()));
    // SQL 和图片只提醒。
    fs::write(dir.join("a.sql"), "x").unwrap();
    fs::write(dir.join("b.PNG"), "x").unwrap();
    git(&dir, &["add", "-A"]);
    let (ok, said) = git(&dir, &["commit", "-qm", "x"]);
    assert!(ok && said.contains("a.sql") && said.contains("b.PNG"), "{said}");
}

#[test]
fn hook_works_in_worktrees_first_commits_and_merges() {
    let (f, dir) = repo();
    let tree = f.dir("tree");
    git(&dir, &["worktree", "add", "-q", "-b", "side", tree.to_str().unwrap()]);
    fs::write(tree.join("a.md"), "x").unwrap();
    git(&tree, &["add", "-A"]);
    assert!(!git(&tree, &["commit", "-qm", "x"]).0);
    // 用户自己跳过之后，别人合并它时不再拦；合并时另外新增的仍然拦。
    assert!(git(&tree, &["commit", "-qnm", "x"]).0);
    fs::write(dir.join("main.rs"), "x").unwrap();
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-qm", "y"]);
    git(&dir, &["merge", "-q", "--no-commit", "side"]);
    fs::write(dir.join("b.md"), "x").unwrap();
    git(&dir, &["add", "-A"]);
    let (ok, said) = git(&dir, &["commit", "-qm", "m"]);
    assert!(!ok && said.contains("b.md") && !said.contains("a.md"), "{said}");
    git(&dir, &["rm", "-q", "--cached", "b.md"]);
    assert!(git(&dir, &["commit", "-qm", "m"]).0);
    fs::remove_file(dir.join("b.md")).unwrap();
    // 有冲突的拣选：文档是对方提交里的，不拦。
    fs::write(tree.join("main.rs"), "对方").unwrap();
    fs::write(tree.join("c.md"), "x").unwrap();
    git(&tree, &["add", "-A"]);
    git(&tree, &["commit", "-qnm", "z"]);
    assert!(!git(&dir, &["cherry-pick", "side"]).0);
    fs::write(dir.join("main.rs"), "合好").unwrap();
    git(&dir, &["add", "-A"]);
    let (ok, said) = git(&dir, &["-c", "core.editor=true", "cherry-pick", "--continue"]);
    assert!(ok, "{said}");
    // 还没有任何提交的仓库。
    let other = f.dir("other");
    git(&other, &["init", "-q"]);
    f.edit("乙方/接口", "乙方/接口", &["other"]).unwrap();
    f.human().set_hook(&other, true).unwrap();
    fs::write(other.join("a.md"), "x").unwrap();
    git(&other, &["add", "-A"]);
    assert!(!git(&other, &["commit", "-qm", "x"]).0);
}

#[test]
fn an_existing_hook_keeps_running_and_comes_back() {
    let f = Fixture::new();
    let dir = f.dir("code");
    git(&dir, &["init", "-q"]);
    let path = dir.join(".git/hooks/pre-commit");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "#!/bin/sh\necho 原来的 >&2\nexit 3\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let original = fs::read(&path).unwrap();
    assert_eq!(hook_state(&dir), HookState::Off);
    // 先装好，再重装一次：不能把自己当成原来的。
    f.human().set_hook(&dir, true).unwrap();
    f.human().set_hook(&dir, true).unwrap();
    fs::write(dir.join("a.rs"), "x").unwrap();
    git(&dir, &["add", "-A"]);
    let (ok, said) = git(&dir, &["commit", "-qm", "x"]);
    assert!(!ok && said.contains("原来的"), "{said}");
    // 内容旧了能看出来，也能去掉。
    let old = fs::read_to_string(&path).unwrap() + "# 旧\n";
    fs::write(&path, old).unwrap();
    assert_eq!(hook_state(&dir), HookState::Outdated);
    // 可能是别人加的内容，留着并说明。
    let note = f.human().set_hook(&dir, false).unwrap().unwrap();
    let kept = note.rsplit(' ').next().unwrap();
    assert!(fs::read_to_string(kept).unwrap().ends_with("# 旧\n"), "{note}");
    assert_eq!(fs::read(&path).unwrap(), original);
    // 不是我们装的，去掉时不动。
    f.human().set_hook(&dir, false).unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn hook_is_refused_where_it_would_not_run() {
    let f = Fixture::new();
    let dir = f.dir("code");
    assert_eq!(hook_state(&dir), HookState::NoRepo);
    assert_eq!(code(f.human().set_hook(&dir, true)), "invalid");
    assert_eq!(code(f.human().set_hook(f.tmp.path(), true)), "invalid");
    git(&dir, &["init", "-q"]);
    git(&dir, &["config", "core.hooksPath", ".husky"]);
    assert!(matches!(hook_state(&dir), HookState::Unusable(_)));
    assert_eq!(code(f.human().set_hook(&dir, true)), "invalid");
    assert!(!dir.join(".husky").exists() && !dir.join(".git/hooks/pre-commit").exists());
}

#[test]
fn dropping_a_repo_removes_its_hook() {
    let (f, dir) = repo();
    let hook = dir.join(".git/hooks/pre-commit");
    assert!(f.edit("甲方/报表", "甲方/报表", &[]).unwrap().notes.is_empty());
    assert!(!hook.exists());
    f.edit("甲方/报表", "甲方/报表", &["code"]).unwrap();
    f.human().set_hook(&dir, true).unwrap();
    f.human().unregister(&name("甲方/报表")).unwrap();
    assert!(!hook.exists());
}

// ---- 配置 ----

#[test]
fn changing_permissions_leaves_the_rest_of_the_config_alone() {
    let f = Fixture::new();
    let text = format!(
        "# 我的说明\nroot = {:?} # 在这\n\n[permissions]\nview = true # 看\nedit = false\n\n[open_with]\nmd = \"kate\"\n",
        f.dir("store")
    );
    fs::write(f.dir("real.toml"), &text).unwrap();
    symlink(f.dir("real.toml"), f.dir("config.toml")).unwrap();
    fs::set_permissions(f.dir("real.toml"), fs::Permissions::from_mode(0o600)).unwrap();
    let wanted = Permissions { view: false, edit: false, ..Permissions::default() };
    f.human().set_permissions(wanted).unwrap();
    let expected = text
        .replace("view = true # 看", "view = false # 看")
        .replace("edit = false\n", "edit = false\nadd = true\ndelete = true\ncross_project = false\n");
    assert_eq!(f.config_text(), expected);
    assert!(f.dir("config.toml").is_symlink());
    assert_eq!(fs::metadata(f.dir("real.toml")).unwrap().mode() & 0o777, 0o600);
    // 写坏了的配置不去动。
    f.write_config("root = 1\n");
    assert_eq!(code(f.human().set_permissions(wanted)), "config_invalid");
    assert_eq!(f.config_text(), "root = 1\n");
}

#[test]
fn permissions_can_be_added_to_a_minimal_config() {
    let f = Fixture::new();
    for text in ["\n[open_with]\nmd = \"kate\"\n", "", "permissions = { view = false }\n"] {
        f.write_config(&format!("root = {:?}\n{text}", f.dir("store")));
        f.human().set_permissions(Permissions { cross_project: true, ..Permissions::default() }).unwrap();
        let value: toml::Table = f.config_text().parse().unwrap();
        assert_eq!(value["permissions"]["cross_project"].as_bool(), Some(true), "{}", f.config_text());
        assert_eq!(value["permissions"]["view"].as_bool(), Some(true));
        assert_eq!(value["root"].as_str(), f.dir("store").to_str());
    }
}

// ---- 更换存放路径 ----

fn ready_to_move() -> Fixture {
    let f = Fixture::new();
    f.write_config(&format!("root = {:?} # 旧\n", f.dir("store")));
    f.add("a.md", "一");
    f.write("a.md", "二").unwrap();
    f.add("gone.md", "三");
    f.agent().delete(&target("gone.md")).unwrap();
    f.add("run.log", "日志");
    symlink("a.md", f.disk("工作文档/链接")).unwrap();
    fs::set_permissions(f.disk("工作文档/a.md"), fs::Permissions::from_mode(0o640)).unwrap();
    f.human().overview().unwrap();
    fs::create_dir(f.dir("new")).unwrap();
    f
}

#[test]
fn moving_the_store_copies_everything_and_keeps_the_old_one() {
    let f = ready_to_move();
    let before = contents(&f.dir("store"));
    let old = f.human().overview().unwrap();
    let mtime =
        |root: &str| fs::metadata(f.dir(root).join("甲方/报表/日报/工作文档/a.md")).unwrap().modified().unwrap();
    let seen = std::cell::RefCell::new(Vec::new());
    let moved = f.human().change_root(&f.dir("new"), &|done, total| seen.borrow_mut().push((done, total))).unwrap();
    assert_eq!((moved.from, moved.to), (f.dir("store"), f.dir("new")));
    let last = *seen.borrow().last().unwrap();
    assert_eq!(last.0, last.1);
    assert_eq!(f.config_text(), format!("root = {:?} # 旧\n", f.dir("new")));
    let mut copied = contents(&f.dir("new"));
    copied.remove(Path::new(".old-roots.json")).unwrap();
    assert_eq!(copied, before);
    assert_eq!(
        (mtime("new"), fs::metadata(f.dir("new/甲方/报表/日报/工作文档/a.md")).unwrap().mode() & 0o777),
        (mtime("store"), 0o640)
    );
    assert!(f.dir("new/甲方/报表/日报/工作文档/链接").is_symlink());

    let new = f.at("new").overview().unwrap();
    let ids = |o: &Overview| o.files.iter().map(|x| (x.id.clone(), x.name.clone(), x.tags.clone())).collect::<Vec<_>>();
    assert_eq!((ids(&new), new.trash.len()), (ids(&old), 1));
    // 旧目录不能再用，免得有人继续往里写。
    assert_eq!(code(f.open(Caller::human(), None)), "bad_root");

    let kept = f.at("new").old_roots().unwrap();
    assert_eq!(kept.iter().map(|r| r.path.clone()).collect::<Vec<_>>(), [f.dir("store")]);
    f.at("new").delete_old_root(&f.dir("store")).unwrap();
    assert!(!f.dir("store").exists());
    assert!(f.at("new").old_roots().unwrap().is_empty());
    assert_eq!(f.at("new").overview().unwrap().files.len(), 2);
}

#[test]
fn a_failed_move_changes_nothing() {
    let f = ready_to_move();
    let before = contents(&f.dir("store"));
    let config = f.config_text();
    let still_old = |why: &str| {
        assert_eq!(f.config_text(), config, "{why}");
        assert_eq!(contents(&f.dir("store")), before, "{why}");
        assert_eq!(f.human().overview().unwrap().files.len(), 2, "{why}");
        assert_eq!(fs::read_dir(f.dir("new")).unwrap().count(), 0, "{why}");
    };
    // 复制出来的坏了。
    let copy = f.dir("new/甲方/报表/日报/工作文档/a.md");
    hook::set(move |s| {
        if s == "root-copied" {
            fs::write(&copy, "坏").unwrap();
        }
    });
    let e = f.human().change_root(&f.dir("new"), &|_, _| {});
    hook::clear();
    assert_eq!(code(e), "corrupt");
    still_old("校验不过");
    // 复制期间外部软件加了文件，或者改了内容又改回来。
    for (step, name, text) in [("root-copied", "b.md", "新"), ("root-copied", "a.md", "二")] {
        let path = f.disk("工作文档").join(name);
        hook::set({
            let path = path.clone();
            move |s| {
                if s == step {
                    fs::write(&path, text).unwrap();
                }
            }
        });
        let e = f.human().change_root(&f.dir("new"), &|_, _| {});
        hook::clear();
        assert_eq!(code(e), "busy");
        if name == "b.md" {
            fs::remove_file(path).unwrap();
        }
        still_old(name);
    }
    // 配置写不进去。
    fs::write(f.dir("config.toml"), "坏的").unwrap();
    assert_eq!(code(f.human().change_root(&f.dir("new"), &|_, _| {})), "config_invalid");
    f.write_config(&config);
    still_old("配置写不进去");
    // 读不了的文件不能悄悄漏掉。
    fs::set_permissions(f.disk("日志临时"), fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(code(f.human().change_root(&f.dir("new"), &|_, _| {})), "io");
    fs::set_permissions(f.disk("日志临时"), fs::Permissions::from_mode(0o755)).unwrap();
    still_old("读不了");
}

#[test]
fn a_killed_move_leaves_one_usable_store() {
    for step in ["root-copied", "root-ready", "config-saved"] {
        let f = ready_to_move();
        // 无论断在哪一步，配置指向的那个目录都是完整能用的。
        hook::set(move |s| assert!(s != step, "中断"));
        let killed = catch_unwind(AssertUnwindSafe(|| f.human().change_root(&f.dir("new"), &|_, _| {})));
        hook::clear();
        assert!(killed.is_err());
        let now = if step == "config-saved" { "new" } else { "store" };
        assert!(f.config_text().contains(f.dir(now).to_str().unwrap()), "{step}");
        assert_eq!(f.at(now).overview().unwrap().files.len(), 2, "{step}");
    }
}

#[test]
fn unsuitable_places_are_refused() {
    let f = ready_to_move();
    fs::create_dir_all(f.dir("repo/.git/objects")).unwrap();
    fs::create_dir_all(f.dir("repo/.git/refs")).unwrap();
    fs::write(f.dir("repo/.git/HEAD"), "").unwrap();
    fs::create_dir_all(f.dir("repo/in")).unwrap();
    fs::create_dir_all(f.dir("store/.versions/in")).unwrap();
    fs::create_dir_all(f.dir("code/in")).unwrap();
    fs::create_dir(f.dir("full")).unwrap();
    fs::write(f.dir("full/x"), "").unwrap();
    for dir in ["没有", "config.toml", "store", "store/.versions/in", "repo/in", "code/in", "full", "."] {
        let dir = f.tmp.path().join(dir);
        assert_eq!(code(f.human().change_root(&dir, &|_, _| {})), "bad_root", "{}", dir.display());
    }
    assert_eq!(code(f.human().change_root(Path::new("相对"), &|_, _| {})), "invalid");
}

#[test]
fn an_old_store_with_newer_changes_is_not_deleted() {
    let f = ready_to_move();
    f.human().change_root(&f.dir("new"), &|_, _| {}).unwrap();
    let late = f.disk("工作文档/后来.md");
    fs::write(&late, "换走之后写的").unwrap();
    let e = f.at("new").delete_old_root(&f.dir("store")).unwrap_err().to_string();
    assert!(e.contains("后来.md"), "{e}");
    assert!(late.exists() && f.disk("工作文档/a.md").exists());
    fs::remove_file(&late).unwrap();
    // 不在记录里的、现在正用着的，都不能删。
    assert_eq!(code(f.at("new").delete_old_root(&f.dir("new"))), "invalid");
    assert_eq!(code(f.at("new").delete_old_root(&f.dir("code"))), "invalid");
    // 换第二次，两个旧目录都还记得。
    fs::create_dir(f.dir("third")).unwrap();
    f.at("new").change_root(&f.dir("third"), &|_, _| {}).unwrap();
    assert_eq!(f.at("third").old_roots().unwrap().len(), 2);
    f.at("third").delete_old_root(&f.dir("store")).unwrap();
    f.at("third").delete_old_root(&f.dir("new")).unwrap();
    assert!(!f.dir("store").exists() && !f.dir("new").exists());
    assert_eq!(f.at("third").overview().unwrap().files.len(), 2);
}

/// 命令行正等着锁的时候换掉了存放路径：不能写进旧目录。
#[test]
fn a_waiting_writer_does_not_write_into_the_old_store() {
    let f = ready_to_move();
    let waiting = f.human();
    f.human().change_root(&f.dir("new"), &|_, _| {}).unwrap();
    let before = contents(&f.dir("store"));
    let new = NewFile { project: Some(name("甲方/报表")), name: Some("迟到.md".into()), ..NewFile::default() };
    assert_eq!(code(waiting.add(Input::Reader(&mut "x".as_bytes()), &new)), "bad_root");
    assert_eq!(contents(&f.dir("store")), before);
}

#[test]
fn the_first_config_is_created_once() {
    let f = Fixture::new();
    fs::create_dir(f.dir("fresh")).unwrap();
    let path = f.dir("新的/satchel/config.toml");
    assert_eq!(code(Config::create(&path, &f.dir("没有"))), "bad_root");
    assert_eq!(code(Config::create(&path, Path::new("相对"))), "invalid");
    assert!(!path.exists());
    Config::create(&path, &f.dir("fresh")).unwrap();
    let config = Config::read(path.clone()).unwrap();
    assert_eq!((config.root, config.permissions), (f.dir("fresh"), Permissions::default()));
    let text = fs::read(&path).unwrap();
    assert_eq!(code(Config::create(&path, &f.dir("store"))), "io");
    assert_eq!(fs::read(&path).unwrap(), text);
}

// ---- 独立检查发现的问题 ----

fn put_hook(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(".git/hooks").join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn commit(dir: &Path, file: &str) -> (bool, String) {
    fs::write(dir.join(file), "x").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", "x"])
}

/// 原有的检查靠 `$0` 认自己是谁、找旁边的文件，接在后面运行时都要照旧。
#[test]
fn an_existing_hook_still_knows_its_own_name() {
    let f = Fixture::new();
    let dir = f.dir("code");
    git(&dir, &["init", "-q"]);
    put_hook(&dir, "旁边.sh", "echo 找到旁边的 >&2\n");
    let body = "set -e\n. \"$(dirname \"$0\")/旁边.sh\"\n[ \"$(basename \"$0\")\" = pre-commit ] || exit 0\nexit 1\n";
    for shebang in ["#!/bin/sh", "#!/bin/sh -e", "#!/usr/bin/env bash", "#! /usr/bin/env -S bash -e"] {
        let text = format!("{shebang}\n{body}");
        let path = put_hook(&dir, "pre-commit", &text);
        f.human().set_hook(&dir, true).unwrap();
        let (ok, said) = commit(&dir, "a.rs");
        assert!(!ok && said.contains("找到旁边的"), "{shebang}: {said}");
        f.human().set_hook(&dir, false).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
    // 不是 shell 的没法这样运行：会看自己名称的不装，不看的照装。
    let path = put_hook(&dir, "pre-commit", "#!/usr/bin/env ruby\nexit 1 if File.basename($0) == 'pre-commit'\n");
    let before = fs::read(&path).unwrap();
    assert_eq!(code(f.human().set_hook(&dir, true)), "invalid");
    assert_eq!((fs::read(&path).unwrap(), hook_state(&dir)), (before, HookState::Off));
    put_hook(&dir, "pre-commit", "#!/usr/bin/env -S awk -f\nBEGIN { print \"来自 awk\" > \"/dev/stderr\"; exit 1 }\n");
    f.human().set_hook(&dir, true).unwrap();
    let (ok, said) = commit(&dir, "a.rs");
    assert!(!ok && said.contains("来自 awk"), "{said}");
}

/// 另一个工具把我们的检查改名后接管，之后又重装：不能互相调用个没完。
#[test]
fn a_tool_that_takes_over_does_not_loop() {
    let (f, dir) = repo();
    let hooks = dir.join(".git/hooks");
    fs::rename(hooks.join("pre-commit"), hooks.join("pre-commit.legacy")).unwrap();
    let tool = "#!/bin/sh\necho 工具 >&2\nexec \"$(dirname \"$0\")/pre-commit.legacy\"\n";
    let path = put_hook(&dir, "pre-commit", tool);
    assert!(!commit(&dir, "a.md").0, "由那个工具接着运行也有效");
    git(&dir, &["rm", "-qf", "a.md"]);
    f.human().set_hook(&dir, true).unwrap();
    assert_eq!(commit(&dir, "a.rs"), (true, "工具\n".into()));
    assert!(!commit(&dir, "a.md").0);
    f.human().set_hook(&dir, false).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), tool);
    assert!(!hooks.join("pre-commit.legacy").exists());
}

#[test]
fn dropping_an_inner_directory_leaves_the_outer_hook() {
    let (f, dir) = repo();
    let inner = dir.join("inner");
    fs::create_dir(&inner).unwrap();
    git(&inner, &["init", "-q"]);
    f.edit("乙方/接口", "乙方/接口", &["code/inner"]).unwrap();
    fs::remove_dir_all(inner.join(".git")).unwrap();
    f.human().unregister(&name("乙方/接口")).unwrap();
    assert_eq!(hook_state(&dir), HookState::On);
}

#[test]
fn a_failed_rename_keeps_the_directories_too() {
    let f = Fixture::new();
    fs::create_dir(f.dir("more")).unwrap();
    f.add("a.md", "一");
    fs::create_dir(f.dir("store/丙方")).unwrap();
    fs::set_permissions(f.dir("store/丙方"), fs::Permissions::from_mode(0o555)).unwrap();
    let before = f.owner("code");
    assert_eq!(code(f.edit("甲方/报表", "丙方/报表", &["more"])), "io");
    fs::set_permissions(f.dir("store/丙方"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!((f.owner("code"), f.owner("more")), (before, None));
}

/// 从 A 换到 B，用户自己删掉 A，再换回 A：A 是正在用的，不能说它是旧目录。
#[test]
fn moving_back_does_not_list_the_current_store() {
    let f = ready_to_move();
    f.human().change_root(&f.dir("new"), &|_, _| {}).unwrap();
    fs::remove_dir_all(f.dir("store")).unwrap();
    fs::create_dir(f.dir("store")).unwrap();
    f.at("new").change_root(&f.dir("store"), &|_, _| {}).unwrap();
    let old = f.human().old_roots().unwrap();
    assert_eq!(old.iter().map(|r| r.path.clone()).collect::<Vec<_>>(), [f.dir("new")]);
    let e = f.human().delete_old_root(&f.dir("store")).unwrap_err().to_string();
    assert!(e.contains("正在用"), "{e}");
    // 旧目录里有只读的目录也删得掉。
    fs::set_permissions(f.dir("new/甲方/报表/日报/工作文档"), fs::Permissions::from_mode(0o555)).unwrap();
    f.human().delete_old_root(&f.dir("new")).unwrap();
    assert!(!f.dir("new").exists());
    assert_eq!(f.human().overview().unwrap().files.len(), 2);
}

// ---- 空任务 ----

#[test]
fn emptied_tasks_disappear_and_come_back() {
    let f = Fixture::new();
    f.add("a.md", "一");
    let tasks = || f.human().overview().unwrap().tasks.into_iter().map(|(_, t)| t).collect::<Vec<_>>();
    assert_eq!(tasks(), ["日报"]);
    // 移走最后一个文件。
    let to = Destination { task: Some("归档".into()), ..Destination::default() };
    f.human().relocate(&target("a.md"), &to).unwrap();
    assert_eq!(tasks(), ["归档"]);
    assert!(!f.dir("store/甲方/报表/日报").exists());
    // 外部删掉的，先放一阵：有的软件保存时先删除再新建。
    let (dir, path) = (f.dir("store/甲方/报表/归档"), f.dir("store/甲方/报表/归档/工作文档/a.md"));
    fs::remove_file(&path).unwrap();
    f.human().overview().unwrap();
    assert!(path.parent().unwrap().is_dir());
    f.human().take_alerts().unwrap();
    let long_ago = SystemTime::now() - Duration::from_secs(120);
    for d in [path.parent().unwrap(), &dir] {
        fs::File::open(d).unwrap().set_modified(long_ago).unwrap();
    }
    assert!(tasks().is_empty() && !dir.exists());
    let id = f.human().trash(&Scope::All).unwrap().entries[0].trash_id.clone();
    f.human().restore(&id, None).unwrap();
    // 删掉最后一个文件，再恢复到原处。
    let gone = f.human().delete(&target("a.md")).unwrap();
    assert!(tasks().is_empty() && !f.dir("store/甲方/报表/归档").exists());
    assert!(f.human().take_alerts().unwrap().is_empty());
    f.human().restore(&gone.trash_id, None).unwrap();
    assert_eq!(tasks(), ["归档"]);
    assert_eq!(f.human().read(&target("a.md"), None).unwrap().bytes().unwrap().0, "一".as_bytes());
}

#[test]
fn tasks_with_anything_else_are_left_alone() {
    let f = Fixture::new();
    let project = f.dir("store/甲方/报表");
    // 用户自己新建的空目录。
    fs::create_dir_all(project.join("待办/工作文档")).unwrap();
    f.human().overview().unwrap();
    assert!(project.join("待办/工作文档").is_dir());
    for (task, extra) in [("一", ".隐藏"), ("二", "工作文档/.草稿"), ("三", "自建目录/")] {
        let new = NewFile { task: Some(task.into()), name: Some("x.md".into()), ..NewFile::default() };
        let added = f.agent().add(Input::Reader(&mut "x".as_bytes()), &new).unwrap();
        let extra = project.join(task).join(extra);
        if extra.to_str().unwrap().ends_with('/') {
            fs::create_dir(&extra).unwrap();
        } else {
            fs::write(&extra, "留着").unwrap();
        }
        f.human().delete(&target(&added.file.id)).unwrap();
        f.human().overview().unwrap();
        assert!(extra.exists(), "{task}");
    }
}

#[test]
fn task_project_and_client_tree_management() {
    let f = Fixture::new();
    let p1: ProjectName = "甲方/报表".parse().unwrap();
    let p2: ProjectName = "乙方/接口".parse().unwrap();

    // 新建空任务并持久化在扫描结果里。
    f.human().create_task(&p1, "需求整理").unwrap();
    assert!(f.human().overview().unwrap().tasks.contains(&(p1.clone(), "需求整理".into())));
    assert_eq!(code(f.human().create_task(&p1, "需求整理")), "already_exists");
    assert_eq!(code(f.agent().create_task(&p1, "别建")), "permission_denied");

    // 放入文件、删除其中一个进回收站，然后改名/跨项目移动任务。
    f.add("a.md", "内容一");
    let gone = f.add("b.md", "内容二");
    let trashed = f.human().delete(&target(&gone.id)).unwrap();
    // 回收站可预览内容。
    let (entry, mut file, size) = f.human().read_trash(&trashed.trash_id).unwrap();
    assert_eq!(entry.name, "b.md");
    let mut buf = String::new();
    std::io::Read::read_to_string(&mut file, &mut buf).unwrap();
    assert_eq!((buf.as_str(), size), ("内容二", "内容二".len() as u64));

    f.human().move_task(&p1, "日报", &p2, "迁移后的日报").unwrap();
    let ov = f.human().overview().unwrap();
    assert!(ov.files.iter().any(|x| x.client == "乙方" && x.project == "接口" && x.task == "迁移后的日报"));
    assert!(
        ov.trash.iter().any(|t| t.client == "乙方" && t.project == "接口" && t.original.starts_with("迁移后的日报/"))
    );

    // 删除任务把里面的文件送进回收站。
    let trashed_n = f.human().delete_task(&p2, "迁移后的日报").unwrap();
    assert_eq!(trashed_n, 1);
    assert!(!f.human().overview().unwrap().tasks.contains(&(p2.clone(), "迁移后的日报".into())));

    // 客户改名与删除。
    f.human().rename_client("甲方", "丙方").unwrap();
    let ov = f.human().overview().unwrap();
    assert!(ov.projects.iter().any(|p| p.name.client == "丙方" && p.name.name == "报表"));
    let (n, notes) = f.human().delete_client("丙方").unwrap();
    assert_eq!(n, 0);
    assert!(notes.is_empty());
    assert!(!f.human().overview().unwrap().projects.iter().any(|p| p.name.client == "丙方"));

    // open_with 配置保存。
    f.write_config(&format!("root = {:?}\n", f.dir("store")));
    let mut map = std::collections::BTreeMap::new();
    map.insert("md".into(), "kate".into());
    map.insert(".CSV".into(), "libreoffice --calc".into());
    f.human().set_open_with(map).unwrap();
    let cfg = Config::read(f.dir("config.toml")).unwrap();
    assert_eq!(cfg.open_with.get("md").map(String::as_str), Some("kate"));
    assert_eq!(cfg.open_with.get("csv").map(String::as_str), Some("libreoffice --calc"));
}

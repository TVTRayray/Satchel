//! 核心库测试：外部改动、中断恢复、索引重建和安全检查。全部在临时目录里进行。

use crate::{
    config::{Config, Permissions},
    fsx::hook,
    *,
};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
};
use tempfile::TempDir;

struct Fixture {
    tmp: TempDir,
    permissions: Permissions,
}

impl Fixture {
    /// 两个项目：`甲方/报表` 登记了 `code/`，`乙方/接口` 登记了 `other/`。
    fn new() -> Fixture {
        let f = Fixture { tmp: tempfile::tempdir().unwrap(), permissions: Permissions::default() };
        for dir in ["store", "index", "code", "other"] {
            fs::create_dir(f.dir(dir)).unwrap();
        }
        for (client, name, repo) in [("甲方", "报表", "code"), ("乙方", "接口", "other")] {
            f.human()
                .register(&Registration {
                    client: Some(client.into()),
                    name: Some(name.into()),
                    repos: vec![f.dir(repo)],
                })
                .unwrap();
        }
        f
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.tmp.path().canonicalize().unwrap().join(name)
    }

    fn open(&self, caller: Caller, cwd: Option<&Path>) -> Result<Satchel> {
        let config = Config {
            path: self.dir("config.toml"),
            root: self.dir("store"),
            permissions: self.permissions,
            open_with: Default::default(),
        };
        Satchel::with_config(caller, config, &self.dir("index"), cwd)
    }

    fn human(&self) -> Satchel {
        self.open(Caller::human(), None).unwrap()
    }

    fn agent(&self) -> Satchel {
        self.open(Caller::agent("Claude").unwrap(), Some(&self.dir("code"))).unwrap()
    }

    /// 在 `甲方/报表/日报` 下的磁盘路径。
    fn disk(&self, rest: &str) -> PathBuf {
        self.dir("store/甲方/报表/日报").join(rest)
    }

    fn add(&self, name: &str, content: &str) -> FileInfo {
        let new = NewFile {
            task: Some("日报".into()),
            name: Some(name.into()),
            tags: vec!["报表".into()],
            ..NewFile::default()
        };
        self.agent().add(Input::Reader(&mut content.as_bytes()), &new).unwrap().file
    }

    fn write(&self, name: &str, content: &str) -> Result<Changed> {
        self.agent().write(&target(name), Input::Reader(&mut content.as_bytes()))
    }

    fn versions(&self, name: &str) -> Vec<VersionRecord> {
        self.agent().versions(&target(name)).unwrap().versions
    }

    fn content(&self, name: &str, version: Option<u32>) -> String {
        let bytes = self.agent().read(&target(name), version).unwrap().bytes().unwrap().0;
        String::from_utf8(bytes).unwrap()
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> =
            self.agent().list(&Filter::default()).unwrap().into_iter().map(|f| f.name).collect();
        names.sort();
        names
    }

    fn alerts(&self, satchel: &Satchel) -> Vec<String> {
        satchel.take_alerts().unwrap().into_iter().map(|w| format!("{} {}", w.path, w.message)).collect()
    }

    fn drop_index(&self) {
        fs::remove_dir_all(self.dir("index")).unwrap();
    }
}

fn target(file: &str) -> Target {
    Target { file: file.into(), ..Target::default() }
}

fn code<T>(result: Result<T>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(e) => e.code(),
    }
}

// ---- 外部改动 ----

#[test]
fn external_edits_keep_the_previous_version() {
    let f = Fixture::new();
    f.add("a.md", "一");
    let file = f.disk("工作文档/a.md");
    // 软件没运行期间改了两次，只记成一个版本。
    fs::write(&file, "二").unwrap();
    fs::write(&file, "三").unwrap();
    let versions = f.versions("a.md");
    assert_eq!(versions.len(), 1);
    assert_eq!((versions[0].n, versions[0].written_by.as_str()), (1, "Claude"));
    assert_eq!(f.content("a.md", Some(1)), "一");
    assert_eq!(f.content("a.md", None), "三");
    assert_eq!(f.agent().locate(&target("a.md")).unwrap().changed_by, EXTERNAL);

    // 恢复后，恢复前的内容也找得回来。
    let done = f.agent().revert(&target("a.md"), 1).unwrap();
    assert_eq!((done.changed, done.saved_version), (true, Some(2)));
    assert_eq!(fs::read_to_string(&file).unwrap(), "一");
    assert_eq!(f.content("a.md", Some(2)), "三");
}

#[test]
fn unchanged_content_makes_no_version() {
    let f = Fixture::new();
    f.add("a.md", "一");
    fs::write(f.disk("工作文档/a.md"), "一").unwrap();
    assert!(!f.write("a.md", "一").unwrap().changed);
    f.agent().revert(&target("a.md"), 1).unwrap_err();
    assert!(f.versions("a.md").is_empty());
}

#[test]
fn edits_that_keep_size_and_mtime_are_noticed() {
    let f = Fixture::new();
    f.add("a.md", "甲");
    let file = f.disk("工作文档/a.md");
    std::thread::sleep(std::time::Duration::from_millis(80));
    f.names();
    let mtime = fs::metadata(&file).unwrap().modified().unwrap();
    fs::write(&file, "乙").unwrap();
    fs::File::options().write(true).open(&file).unwrap().set_modified(mtime).unwrap();
    assert_eq!(f.versions("a.md").len(), 1);
}

#[test]
fn logs_and_large_files_keep_no_versions() {
    let f = Fixture::new();
    f.add("run.log", "一");
    assert_eq!(f.write("run.log", "二").unwrap().saved_version, None);
    fs::write(f.disk("日志临时/run.log"), "三").unwrap();
    assert!(f.versions("run.log").is_empty());

    f.add("big.bin", "");
    let big = f.disk("工作文档/big.bin");
    fs::File::options().write(true).open(&big).unwrap().set_len(VERSION_SIZE_LIMIT + 1).unwrap();
    // 变大之前的小内容有留底，仍算一个旧版本。
    assert_eq!(f.versions("big.bin").len(), 1);
    fs::write(&big, "小").unwrap();
    assert_eq!(f.versions("big.bin").len(), 1);
    // 写满真实数据的大文件，经命令和直接改盘都一样；没有留底也要说一声才能放心删。
    let full: Vec<u8> = (0..VERSION_SIZE_LIMIT as u32 / 4 + 1).flat_map(u32::to_le_bytes).collect();
    let new = NewFile { task: Some("日报".into()), name: Some("full.bin".into()), ..NewFile::default() };
    let info = f.agent().add(Input::Reader(&mut full.as_slice()), &new).unwrap().file;
    assert_eq!((info.size, info.keeps_versions), (full.len() as u64, false));
    assert!(f.agent().read(&target("full.bin"), None).unwrap().bytes().unwrap().0 == full);
    assert_eq!(f.write("full.bin", "小").unwrap().saved_version, None);
    fs::write(&info.path, &full).unwrap();
    // 变大之前的“小”有留底。
    assert_eq!(f.versions("full.bin").len(), 1);
    assert_eq!(f.content("full.bin", Some(1)), "小");

    // 日志改成普通文件后开始留版本。
    let to = Destination { name: Some("run.md".into()), ..Destination::default() };
    f.agent().relocate(&target("run.log"), &to).unwrap();
    f.write("run.md", "四").unwrap();
    assert_eq!(f.content("run.md", Some(1)), "三");
}

#[test]
fn files_dropped_into_the_directory_are_picked_up() {
    let f = Fixture::new();
    f.add("a.md", "一");
    fs::create_dir_all(f.disk("输入资料/附件")).unwrap();
    fs::write(f.disk("输入资料/附件/需求.txt"), "停炉说明").unwrap();
    fs::write(f.disk("随手放.md"), "换秤").unwrap();
    fs::write(f.disk("输入资料/.需求.txt.swp"), "x").unwrap();
    fs::write(f.dir("store/迷路.md"), "x").unwrap();
    assert_eq!(f.names(), ["a.md", "随手放.md", "需求.txt"]);
    let nested = f.agent().locate(&target("附件/需求.txt")).unwrap();
    assert_eq!((nested.usage, nested.source.as_str()), (Some(Usage::Input), EXTERNAL));
    assert_eq!(f.agent().locate(&target("随手放.md")).unwrap().usage, None);
    // 可以再归到某个用途；子目录里的文件移动时保留子目录。
    let to = Destination { usage: Some(Usage::Document), ..Destination::default() };
    assert_eq!(f.agent().relocate(&target("随手放.md"), &to).unwrap().file.path, f.disk("工作文档/随手放.md"));
    assert_eq!(f.agent().relocate(&target("需求.txt"), &to).unwrap().file.path, f.disk("工作文档/附件/需求.txt"));
    // 放错层级的文件只有能看全部的人看得到提示。
    let warned = |s: Satchel| s.reindex().unwrap().warnings.iter().any(|w| w.path == "迷路.md");
    assert!(warned(f.human()) && !warned(f.agent()));
}

#[test]
fn external_rename_keeps_id_tags_and_versions() {
    let f = Fixture::new();
    let id = f.add("a.md", "一").id;
    f.write("a.md", "二").unwrap();
    fs::rename(f.disk("工作文档/a.md"), f.disk("工作文档/b.md")).unwrap();
    let info = f.agent().locate(&target("b.md")).unwrap();
    assert_eq!((info.id.as_str(), info.tags.as_slice()), (id.as_str(), ["报表".to_owned()].as_slice()));
    assert_eq!(f.content("b.md", Some(1)), "一");

    // 移到另一个任务，再整体改任务目录的名称。
    fs::create_dir_all(f.dir("store/甲方/报表/周报/交付物")).unwrap();
    fs::rename(f.disk("工作文档/b.md"), f.dir("store/甲方/报表/周报/交付物/b.md")).unwrap();
    assert_eq!(f.agent().locate(&target("周报/交付物/b.md")).unwrap().id, id);
    fs::rename(f.dir("store/甲方/报表/周报"), f.dir("store/甲方/报表/月报")).unwrap();
    f.drop_index();
    assert_eq!(f.agent().locate(&target("月报/交付物/b.md")).unwrap().id, id);
    assert_eq!(f.names(), ["b.md"]);
    assert!(f.agent().trash(&Scope::Current).unwrap().entries.is_empty());
}

#[test]
fn external_delete_is_recoverable() {
    let f = Fixture::new();
    let id = f.add("a.md", "一").id;
    f.add("run.log", "日志");
    fs::remove_dir_all(f.disk("")).unwrap();
    assert!(f.names().is_empty());
    let trash = f.agent().trash(&Scope::Current).unwrap().entries;
    assert_eq!(trash.len(), 1);
    assert_eq!((trash[0].name.as_str(), trash[0].deleted_by.as_str()), ("a.md", EXTERNAL));
    let restored = f.agent().restore(&trash[0].trash_id, None).unwrap();
    assert_eq!((restored.id, restored.tags), (id.clone(), vec!["报表".to_owned()]));
    assert_eq!(f.content("a.md", None), "一");

    // 删掉后又在原处放回一个（有些软件这样保存），仍是同一个文件。
    fs::remove_file(f.disk("工作文档/a.md")).unwrap();
    assert!(f.names().is_empty());
    fs::write(f.disk("工作文档/a.md"), "二").unwrap();
    assert_eq!(f.agent().locate(&target("a.md")).unwrap().id, id);
    assert_eq!(f.content("a.md", Some(1)), "一");
    assert!(f.agent().trash(&Scope::Current).unwrap().entries.is_empty());
}

#[test]
fn copied_task_directory_gets_its_own_ids() {
    let f = Fixture::new();
    let id = f.add("a.md", "一").id;
    f.names();
    let copy = f.dir("store/甲方/报表/A副本/工作文档");
    fs::create_dir_all(&copy).unwrap();
    fs::copy(f.disk("工作文档/a.md"), copy.join("a.md")).unwrap();
    fs::copy(f.disk(".meta.json"), copy.parent().unwrap().join(".meta.json")).unwrap();
    assert_eq!(f.agent().locate(&target("日报/工作文档/a.md")).unwrap().id, id);
    let copied = f.agent().locate(&target("A副本/工作文档/a.md")).unwrap();
    assert_ne!(copied.id, id);
    assert_eq!(copied.tags, ["报表"]);
    assert_eq!(code(f.agent().locate(&target("a.md"))), "ambiguous");
}

#[test]
fn unreadable_directory_is_not_a_deletion() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    f.add("a.md", "一");
    let dir = f.disk("工作文档");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
    let readable = fs::read_dir(&dir).is_ok();
    let hidden = f.names();
    let trash = f.agent().trash(&Scope::Current).unwrap().entries;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    if !readable {
        assert!(hidden.is_empty() && trash.is_empty());
    }
    assert_eq!(f.agent().locate(&target("a.md")).unwrap().tags, ["报表"]);
}

// ---- 重建与损坏 ----

#[test]
fn everything_survives_losing_the_index() {
    let f = Fixture::new();
    f.add("a.md", "一");
    f.write("a.md", "二").unwrap();
    f.add("b.sql", "select 1");
    f.add("c.md", "废弃");
    f.agent().delete(&target("c.md")).unwrap();
    let state = || {
        let agent = f.agent();
        format!(
            "{:?}{:?}{:?}{:?}",
            agent.list(&Filter::default()).unwrap(),
            agent.versions(&target("a.md")).unwrap(),
            agent.trash(&Scope::Current).unwrap().entries,
            agent.projects().unwrap()
        )
    };
    let before = state();
    f.drop_index();
    assert_eq!(state(), before);
    f.agent().reindex().unwrap();
    assert_eq!(state(), before);
    // 索引变成垃圾也能自己恢复。
    let db = fs::read_dir(f.dir("index")).unwrap().next().unwrap().unwrap().path();
    fs::write(&db, "不是数据库".repeat(1000)).unwrap();
    assert_eq!(state(), before);
}

#[test]
fn store_can_be_copied_elsewhere() {
    let mut f = Fixture::new();
    f.add("a.md", "一");
    f.write("a.md", "二").unwrap();
    let copied = Fixture { tmp: tempfile::tempdir().unwrap(), permissions: f.permissions };
    let status = std::process::Command::new("cp").arg("-r").arg(f.dir("store")).arg(copied.dir("")).status().unwrap();
    assert!(status.success());
    f.permissions.cross_project = true;
    let old = f.agent().versions(&target("a.md")).unwrap();
    let project = Some("甲方/报表".parse().unwrap());
    let new = copied.human().versions(&Target { project, ..target("a.md") }).unwrap();
    assert_eq!((new.file.id, new.file.tags), (old.file.id, old.file.tags));
    assert_eq!(new.versions.len(), 1);
}

#[test]
fn broken_meta_is_set_aside_and_rebuilt_from_the_index() {
    let f = Fixture::new();
    let id = f.add("a.md", "一").id;
    fs::write(f.disk(".meta.json"), "{ 坏了").unwrap();
    let info = f.agent().locate(&target("a.md")).unwrap();
    assert_eq!((info.id, info.tags), (id, vec!["报表".to_owned()]));
    let aside = fs::read_dir(f.disk(""))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".meta.json.bad-"));
    assert_eq!(aside.count(), 1);
    // 索引也没有时，文件本身仍在。
    fs::write(f.disk(".meta.json"), "").unwrap();
    f.drop_index();
    assert_eq!(f.names(), ["a.md"]);
}

/// `日报` 里有一个改过一次的 `a.md`，`周报` 和 `乙方/接口` 里各有一个文件。返回 `a.md` 的编号。
fn with_neighbours(f: &Fixture) -> String {
    let id = f.add("a.md", "第一版内容").id;
    f.write("a.md", "第二版内容").unwrap();
    let new = |project: Option<ProjectName>, task: &str, name: &str| NewFile {
        project,
        task: Some(task.into()),
        name: Some(name.into()),
        ..NewFile::default()
    };
    f.agent().add(Input::Reader(&mut "周".as_bytes()), &new(None, "周报", "b.md")).unwrap();
    let other = ProjectName::new("乙方", "接口").unwrap();
    f.human().add(Input::Reader(&mut "乙".as_bytes()), &new(Some(other), "联调", "c.md")).unwrap();
    id
}

/// 让 `日报` 的记录变成更新版本写的，返回原来的和现在的内容。
fn seal(f: &Fixture) -> (String, String) {
    let good = fs::read_to_string(f.disk(".meta.json")).unwrap();
    let newer = good.replacen("\"format\": 1", "\"format\": 2", 1);
    assert_ne!(good, newer);
    fs::write(f.disk(".meta.json"), &newer).unwrap();
    (good, newer)
}

fn assert_intact(f: &Fixture, id: &str) {
    let info = f.agent().locate(&target("a.md")).unwrap();
    assert_eq!((info.id.as_str(), info.source.as_str()), (id, "Claude"));
    assert_eq!(info.tags, ["报表"]);
    assert_eq!(f.content("a.md", Some(1)), "第一版内容");
    // 全文搜索也要恢复。
    assert_eq!(f.agent().search(&["第二版内容".into()], &Filter::default(), 9).unwrap().total, 1);
}

#[test]
fn unreadable_meta_only_affects_its_own_task() {
    let f = Fixture::new();
    let id = with_neighbours(&f);
    let (good, newer) = seal(&f);

    // 其他任务和项目照常读写。
    assert_eq!(f.names(), ["b.md"]);
    f.write("b.md", "周二").unwrap();
    let everything = f.human().overview().unwrap();
    assert_eq!(everything.files.len(), 2);
    // 界面要能说出是哪个任务、为什么。
    let (task, reason) = everything.sealed.iter().next().unwrap();
    assert_eq!((everything.sealed.len(), task.as_str()), (1, "甲方/报表/日报"));
    assert!(reason.contains("更新版本"), "{reason}");
    assert!(everything.tasks.iter().any(|(_, task)| task == "日报"));
    assert!(everything.warnings.iter().any(|w| &w.path == task && w.urgent && w.message.contains(reason.as_str())));
    // 找里面的文件时说明原因，而不是只说没有。
    let missing = f.agent().locate(&target("a.md")).unwrap_err();
    assert!(missing.code() == "not_found" && missing.to_string().contains("甲方/报表/日报"), "{missing}");

    // 不算被删除，不改动记录；期间外部放进来的文件也先不动。
    fs::write(f.disk("工作文档/new.md"), "外部新文件").unwrap();
    f.names();
    assert!(f.human().trash(&Scope::All).unwrap().entries.is_empty());
    assert!(!f.alerts(&f.human()).iter().any(|a| a.contains("删除")));
    assert_eq!(fs::read_to_string(f.disk(".meta.json")).unwrap(), newer);
    let aside = |e: &fs::DirEntry| e.file_name().to_string_lossy().contains(".bad-");
    assert!(!fs::read_dir(f.disk("")).unwrap().flatten().any(|e| aside(&e)));

    fs::write(f.disk(".meta.json"), good).unwrap();
    assert_eq!(f.names(), ["a.md", "b.md", "new.md"]);
    assert_intact(&f, &id);
    assert!(f.human().overview().unwrap().sealed.is_empty());
}

#[test]
fn nothing_is_put_into_a_task_whose_meta_is_unreadable() {
    let f = Fixture::new();
    with_neighbours(&f);
    let gone = f.add("gone.md", "删掉的");
    let trash_id = f.agent().delete(&target("gone.md")).unwrap().trash_id;
    seal(&f);
    let before = tree(&f.dir("store/甲方"));
    let new = NewFile { task: Some("日报".into()), name: Some("x.sql".into()), ..NewFile::default() };
    for satchel in [f.agent(), f.human()] {
        let new = NewFile { project: Some(ProjectName::new("甲方", "报表").unwrap()), ..new.clone() };
        let refused = satchel.add(Input::Reader(&mut "x".as_bytes()), &new).unwrap_err();
        assert!(refused.code() == "corrupt" && refused.to_string().contains("更新版本"), "{refused}");
        let to = Destination { task: Some("日报".into()), ..Destination::default() };
        assert_eq!(code(satchel.relocate(&target("甲方/报表/周报/工作文档/b.md"), &to)), "corrupt");
        assert_eq!(code(satchel.restore(&trash_id, None)), "corrupt");
        assert_eq!(code(satchel.restore(&trash_id, Some("别名.md"))), "corrupt");
    }
    assert_eq!(tree(&f.dir("store/甲方")), before);
    let entries = f.agent().trash(&Scope::Current).unwrap().entries;
    assert_eq!((entries.len(), entries[0].name.as_str()), (1, gone.name.as_str()));

    // “公共”还没登记时，也不因为一次被拒绝的存入而登记。
    let rules = f.dir("store/甲方/公共/规范");
    fs::create_dir_all(&rules).unwrap();
    fs::write(rules.join(".meta.json"), r#"{ "format": 2 }"#).unwrap();
    let new = NewFile { task: Some("规范".into()), ..shared("y.md") };
    let refused = f.agent().add(Input::Reader(&mut "y".as_bytes()), &new).unwrap_err();
    // 看不到“公共”的只知道现在不能存。
    assert!(refused.code() == "corrupt" && !refused.to_string().contains("版本"), "{refused}");
    assert!(!f.dir("store/甲方/公共/.project.json").exists());
}

#[test]
fn every_kind_of_unreadable_meta_is_waited_out() {
    let mode = |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    type Step<'a> = Box<dyn Fn(&Fixture) + 'a>;
    let cases: [(&str, Step, Step); 6] = [
        (
            "没有权限",
            Box::new(|f| mode(&f.disk(".meta.json"), 0o000)),
            Box::new(|f| mode(&f.disk(".meta.json"), 0o644)),
        ),
        (
            "被换成目录",
            Box::new(|f| {
                fs::rename(f.disk(".meta.json"), f.dir("saved")).unwrap();
                fs::create_dir(f.disk(".meta.json")).unwrap();
            }),
            Box::new(|f| {
                fs::remove_dir(f.disk(".meta.json")).unwrap();
                fs::rename(f.dir("saved"), f.disk(".meta.json")).unwrap();
            }),
        ),
        (
            "被换成符号链接",
            Box::new(|f| {
                fs::rename(f.disk(".meta.json"), f.dir("saved")).unwrap();
                symlink(f.dir("saved"), f.disk(".meta.json")).unwrap();
            }),
            Box::new(|f| {
                fs::remove_file(f.disk(".meta.json")).unwrap();
                fs::rename(f.dir("saved"), f.disk(".meta.json")).unwrap();
            }),
        ),
        // 不能另存后重建；标签只有索引里还有。
        (
            "损坏而目录不可写",
            Box::new(|f| {
                fs::write(f.disk(".meta.json"), "{ 坏了").unwrap();
                mode(&f.disk(""), 0o555);
            }),
            Box::new(|f| mode(&f.disk(""), 0o755)),
        ),
        // 能写不能列：如果照常存入，会用残缺的记录盖掉原来的。
        ("任务目录列不出来", Box::new(|f| mode(&f.disk(""), 0o300)), Box::new(|f| mode(&f.disk(""), 0o755))),
        (
            "项目目录列不出来",
            Box::new(|f| mode(&f.dir("store/甲方/报表"), 0o300)),
            Box::new(|f| mode(&f.dir("store/甲方/报表"), 0o755)),
        ),
    ];
    for (name, break_it, fix_it) in cases {
        let f = Fixture::new();
        let id = with_neighbours(&f);
        break_it(&f);
        let everything = f.human().overview().unwrap();
        // 用 root 运行时权限拦不住，没有可测的。
        let ignored = everything.files.iter().any(|file| file.name == "a.md");
        if !ignored {
            assert!(everything.files.iter().any(|file| file.name == "c.md"), "{name}");
            assert_eq!(everything.sealed.len(), 1, "{name}");
            let new = NewFile { task: Some("日报".into()), name: Some("x.md".into()), ..NewFile::default() };
            assert_eq!(code(f.agent().add(Input::Reader(&mut "x".as_bytes()), &new)), "corrupt", "{name}");
        }
        // 重建索引也不能把只有索引里还有的标签丢掉。
        f.human().reindex().unwrap();
        fix_it(&f);
        assert_intact(&f, &id);
        assert!(f.human().overview().unwrap().sealed.is_empty(), "{name}");
        assert!(f.human().trash(&Scope::All).unwrap().entries.is_empty(), "{name}");
    }
}

#[test]
fn a_copy_of_an_unreadable_task_does_not_take_over_its_ids() {
    let f = Fixture::new();
    let id = with_neighbours(&f);
    let copy = f.dir("store/甲方/报表/日报副本");
    fs::create_dir_all(copy.join("工作文档")).unwrap();
    fs::copy(f.disk(".meta.json"), copy.join(".meta.json")).unwrap();
    fs::copy(f.disk("工作文档/a.md"), copy.join("工作文档/a.md")).unwrap();
    let (good, _) = seal(&f);
    let copied = f.agent().locate(&target("日报副本/工作文档/a.md")).unwrap();
    assert!(copied.id != id && copied.tags == ["报表"]);
    f.write("日报副本/工作文档/a.md", "只改副本").unwrap();
    fs::write(f.disk(".meta.json"), good).unwrap();
    assert_eq!(f.versions("日报/工作文档/a.md").len(), 1);
    assert_eq!(f.agent().locate(&target("日报/工作文档/a.md")).unwrap().id, id);
}

#[test]
fn an_interrupted_write_waits_for_an_unreadable_task() {
    let f = Fixture::new();
    let id = with_neighbours(&f);
    hook::disable_exchange();
    at_step("moved-aside", || panic!("被杀"));
    killed_at(&f, "moved-aside", |s| {
        let _ = s.write(&target("a.md"), Input::Reader(&mut "第三版".as_bytes()));
    });
    let (good, _) = seal(&f);
    let user = f.human();
    assert_eq!(user.overview().unwrap().files.len(), 2);
    assert!(!f.disk("工作文档/a.md").exists());
    assert!(f.alerts(&user).iter().any(|a| a.contains("无法收尾") && a.contains("更新版本")));
    fs::write(f.disk(".meta.json"), good).unwrap();
    assert_intact(&f, &id);
    assert!(swap_is_empty(&f));
}

#[test]
fn an_unwritable_task_does_not_stop_the_others() {
    let f = Fixture::new();
    let id = with_neighbours(&f);
    fs::write(f.disk("工作文档/a.md"), "外部改过").unwrap();
    fs::set_permissions(f.disk(""), fs::Permissions::from_mode(0o555)).unwrap();
    for _ in 0..2 {
        assert_eq!(f.names(), ["a.md", "b.md"]);
        assert_eq!(f.versions("a.md").len(), 2);
    }
    let writable = fs::write(f.disk("probe"), "").is_ok();
    let agent = f.agent();
    agent.list(&Filter::default()).unwrap();
    let told = f.alerts(&agent);
    fs::set_permissions(f.disk(""), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(writable || told.iter().any(|a| a.contains("没能写进 .meta.json")), "{told:?}");
    f.names();
    f.drop_index();
    assert_eq!((f.agent().locate(&target("a.md")).unwrap().id, f.versions("a.md").len()), (id, 2));
}

/// 报了失败就不能已经改了文件，不然 agent 会重试或者以为没做成。
#[test]
fn a_failed_command_leaves_an_unwritable_task_alone() {
    let f = Fixture::new();
    f.add("a.md", "一");
    f.add("旧.md", "旧");
    let trashed = f.agent().delete(&target("旧.md")).unwrap().trash_id;
    let elsewhere = NewFile { name: Some("别处.md".into()), ..NewFile::default() };
    f.agent().add(Input::Reader(&mut "别处".as_bytes()), &elsewhere).unwrap();
    // 用途目录仍然可写，只有记录写不进去。
    fs::set_permissions(f.disk(""), fs::Permissions::from_mode(0o555)).unwrap();
    let writable = fs::write(f.disk("probe"), "").is_ok();
    let agent = f.agent();
    let new = NewFile { task: Some("日报".into()), name: Some("新.md".into()), ..NewFile::default() };
    let rename = Destination { name: Some("改名.md".into()), ..Destination::default() };
    let into = Destination { task: Some("日报".into()), ..Destination::default() };
    let failed = [
        agent.add(Input::Reader(&mut "新".as_bytes()), &new).err(),
        agent.write(&target("a.md"), Input::Reader(&mut "二".as_bytes())).err(),
        agent.relocate(&target("a.md"), &rename).err(),
        agent.relocate(&target("别处.md"), &into).err(),
        agent.delete(&target("a.md")).err(),
        agent.restore(&trashed, None).err(),
    ];
    let names = f.names();
    let content = f.content("a.md", None);
    let bin = f.agent().trash(&Scope::Current).unwrap().entries.len();
    fs::set_permissions(f.disk(""), fs::Permissions::from_mode(0o755)).unwrap();
    if writable {
        return; // 以 root 运行时没有不可写的目录。
    }
    for (i, e) in failed.into_iter().enumerate() {
        assert!(e.unwrap_or_else(|| panic!("第 {i} 条没有失败")).to_string().contains("没有改动任何文件"), "{i}");
    }
    assert_eq!((names, content, bin), (vec!["a.md".into(), "别处.md".into()], "一".into(), 1));
    assert_eq!(f.versions("a.md").len(), 0);
}

/// 日志没有基线，移走后被杀、又放不回去时，`.swap` 里的就是唯一一份。
#[test]
fn the_only_copy_is_kept_until_it_can_be_put_back() {
    let f = Fixture::new();
    f.add("a.log", "原来");
    hook::disable_exchange();
    at_step("moved-aside", || panic!("被杀"));
    killed_at(&f, "moved-aside", |s| {
        let _ = s.write(&target("a.log"), Input::Reader(&mut "新的".as_bytes()));
    });
    let dir = f.disk("日志临时");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let user = f.human();
    user.overview().unwrap();
    let told = f.alerts(&user);
    let back = f.disk("日志临时/a.log").exists();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(back || told.iter().any(|a| a.contains("无法收尾")), "{told:?}");
    f.names();
    assert_eq!(f.content("a.log", None), "原来");
    assert!(swap_is_empty(&f));
}

#[test]
fn hand_edited_meta_cannot_point_outside() {
    let f = Fixture::new();
    let id = f.add("a.md", "一").id;
    f.write("a.md", "二").unwrap();
    let outside = |f: &Fixture| {
        let mut names: Vec<_> = fs::read_dir(f.dir("")).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        names
    };
    let before = outside(&f);
    let text = fs::read_to_string(f.disk(".meta.json")).unwrap();
    // 编号会拼成 .versions/files/<编号>.json；这个值正好指向存放路径旁边的 pwn.json。
    let escaping = text.replace(&id, "../../../pwn");
    fs::write(f.disk(".meta.json"), &escaping).unwrap();
    // 索引还在：沿用原编号，旧版本仍对得上。
    f.write("a.md", "三").unwrap();
    assert_eq!(f.agent().locate(&target("a.md")).unwrap().id, id);
    assert_eq!((f.content("a.md", Some(1)), f.content("a.md", Some(2))), ("一".into(), "二".into()));
    // 索引也没有：换新编号并说明，标签仍在。
    fs::write(f.disk(".meta.json"), &escaping).unwrap();
    f.drop_index();
    let agent = f.agent();
    let info = agent.locate(&target("a.md")).unwrap();
    assert_eq!((info.id.len(), info.tags.as_slice()), (12, ["报表".to_owned()].as_slice()));
    assert!(f.alerts(&agent)[0].contains("编号不正确"));
    f.write("a.md", "四").unwrap();

    // 位置越界的记录被忽略；哈希不合格的按内容重算，标签仍在。
    let text = fs::read_to_string(f.disk(".meta.json")).unwrap();
    let hash = f.agent().locate(&target("a.md")).unwrap().revision;
    let bad = text.replace(&hash, "../../x");
    let entry = bad[bad.find("\"工作文档/a.md\"").unwrap()..bad.rfind("}\n  }").unwrap()].to_owned() + "}";
    let bad =
        bad.replace("\"files\": {", &format!("\"files\": {{ {},", entry.replace("工作文档/a.md", "../../../../x")));
    fs::write(f.disk(".meta.json"), bad).unwrap();
    let agent = f.agent();
    assert_eq!(agent.list(&Filter::default()).unwrap().len(), 1);
    assert_eq!(agent.locate(&target("a.md")).unwrap().tags, ["报表"]);
    assert!(f.alerts(&agent).iter().any(|a| a.contains("不合格的位置")));
    f.add("b.md", "x");
    assert_eq!(outside(&f), before);
}

// ---- 中断 ----

#[test]
fn interrupted_move_keeps_the_same_file() {
    let f = Fixture::new();
    let id = f.add("a.md", "一").id;
    let old_meta = fs::read(f.disk(".meta.json")).unwrap();
    let to = Destination { task: Some("周报".into()), ..Destination::default() };
    f.agent().relocate(&target("a.md"), &to).unwrap();
    // 新位置写完，旧位置的 .meta.json 还没更新，空目录也还在。
    fs::create_dir_all(f.disk("工作文档")).unwrap();
    fs::write(f.disk(".meta.json"), old_meta).unwrap();
    f.drop_index();
    assert_eq!(f.agent().locate(&target("a.md")).unwrap().id, id);
    assert!(f.agent().trash(&Scope::Current).unwrap().entries.is_empty());
}

#[test]
fn interrupted_delete_and_restore_settle() {
    let f = Fixture::new();
    let id = f.add("a.md", "一").id;
    let meta = fs::read(f.disk(".meta.json")).unwrap();
    let trashed = f.agent().delete(&target("a.md")).unwrap();
    // 文件已进回收站，.meta.json 还没更新，空目录也还在。
    fs::create_dir_all(f.disk("工作文档")).unwrap();
    fs::write(f.disk(".meta.json"), &meta).unwrap();
    f.drop_index();
    assert!(f.names().is_empty());
    assert_eq!(f.agent().trash(&Scope::Current).unwrap().entries.len(), 1);

    // 恢复时文件已移回，记录还没写。
    let dir = f.dir("store/.trash").join(&trashed.trash_id);
    fs::rename(dir.join("file/a.md"), f.disk("工作文档/a.md")).unwrap();
    let info = f.agent().locate(&target("a.md")).unwrap();
    assert_eq!((info.id, info.tags), (id, vec!["报表".to_owned()]));
    assert!(!dir.exists());
    assert!(f.agent().trash(&Scope::Current).unwrap().entries.is_empty());
}

#[test]
fn interrupted_write_does_not_duplicate_the_version() {
    let f = Fixture::new();
    f.add("a.md", "一");
    let meta = fs::read(f.disk(".meta.json")).unwrap();
    f.write("a.md", "二").unwrap();
    // 内容和版本记录写完，.meta.json 还没更新。
    fs::write(f.disk(".meta.json"), meta).unwrap();
    f.drop_index();
    assert_eq!(f.versions("a.md").len(), 1);
    assert_eq!(f.content("a.md", None), "二");
}

// ---- 版本冲突与身份 ----

#[test]
fn stale_revision_is_a_conflict() {
    let f = Fixture::new();
    f.add("a.md", "一");
    let (_, revision) = f.human().read(&target("a.md"), None).unwrap().bytes().unwrap();
    fs::write(f.disk("工作文档/a.md"), "agent 改的").unwrap();
    let stale = Target { expected: Some(revision), ..target("a.md") };
    let human = f.human();
    assert_eq!(code(human.write(&stale, Input::Reader(&mut "我改的".as_bytes()))), "conflict");
    assert_eq!(
        code(human.relocate(&stale, &Destination { name: Some("b.md".into()), ..Default::default() })),
        "conflict"
    );
    assert_eq!(code(human.tag(&stale, &["x".into()], &[])), "conflict");
    assert_eq!(code(human.delete(&stale)), "conflict");
    assert_eq!(code(human.revert(&stale, 1)), "conflict");
    assert_eq!(f.content("a.md", None), "agent 改的");
    assert_eq!(f.content("a.md", Some(1)), "一");

    let (_, revision) = human.read(&target("a.md"), None).unwrap().bytes().unwrap();
    let fresh = Target { expected: Some(revision), ..target("a.md") };
    human.write(&fresh, Input::Reader(&mut "我改的".as_bytes())).unwrap();
    assert_eq!(f.content("a.md", Some(2)), "agent 改的");
}

#[test]
fn human_ignores_the_switches() {
    let mut f = Fixture::new();
    f.permissions = Permissions { add: false, view: false, edit: false, delete: false, cross_project: false };
    let human = f.human();
    let new =
        NewFile { project: Some("乙方/接口".parse().unwrap()), name: Some("a.md".into()), ..NewFile::default() };
    human.add(Input::Reader(&mut "一".as_bytes()), &new).unwrap();
    human.write(&target("a.md"), Input::Reader(&mut "二".as_bytes())).unwrap();
    let to = Destination { project: Some("甲方/报表".parse().unwrap()), ..Destination::default() };
    human.relocate(&target("a.md"), &to).unwrap();
    let trashed = human.delete(&target("a.md")).unwrap();
    human.restore(&trashed.trash_id, None).unwrap();
    let all = Filter { scope: Scope::All, ..Filter::default() };
    assert_eq!(human.list(&all).unwrap()[0].project, "报表");
}

#[test]
fn agent_never_writes_to_another_project() {
    let mut f = Fixture::new();
    f.permissions.cross_project = true;
    let project: ProjectName = "乙方/接口".parse().unwrap();
    let new = NewFile { project: Some(project.clone()), name: Some("a.md".into()), ..NewFile::default() };
    let theirs = f.human().add(Input::Reader(&mut "一".as_bytes()), &new).unwrap().file;
    let agent = f.agent();
    assert_eq!(code(agent.add(Input::Reader(&mut "一".as_bytes()), &new)), "permission_denied");
    // 指明项目、只给编号、给绝对路径，三种写法都一样。
    for t in [
        Target { project: Some(project.clone()), ..target("a.md") },
        target(&theirs.id),
        target(theirs.path.to_str().unwrap()),
        target("乙方/接口/未归类/工作文档/a.md"),
    ] {
        agent.read(&t, None).unwrap();
        assert_eq!(code(agent.write(&t, Input::Reader(&mut "改".as_bytes()))), "permission_denied");
        assert_eq!(code(agent.tag(&t, &["x".into()], &[])), "permission_denied");
        assert_eq!(code(agent.delete(&t)), "permission_denied");
        assert_eq!(code(agent.revert(&t, 1)), "permission_denied");
        let to = Destination { name: Some("b.md".into()), ..Destination::default() };
        assert_eq!(code(agent.relocate(&t, &to)), "permission_denied");
    }
    // 也不能把自己的文件移过去，或恢复别人的回收站。
    f.add("mine.md", "我的");
    let to = Destination { project: Some(project), ..Destination::default() };
    assert_eq!(code(agent.relocate(&target("mine.md"), &to)), "permission_denied");
    let trashed = f.human().delete(&target(&theirs.id)).unwrap();
    assert_eq!(code(agent.restore(&trashed.trash_id, None)), "permission_denied");
    assert!(!theirs.path.exists());
}

// ---- 安全 ----

#[test]
fn symlinks_do_not_lead_outside() {
    let f = Fixture::new();
    f.add("a.md", "一");
    let outside = f.dir("outside");
    fs::create_dir_all(outside.join("工作文档")).unwrap();
    fs::write(outside.join("工作文档/秘密.md"), "秘密").unwrap();
    symlink(&outside, f.dir("store/甲方/报表/链接任务")).unwrap();
    symlink(outside.join("工作文档"), f.disk("交付物")).unwrap();
    symlink(outside.join("工作文档/秘密.md"), f.disk("工作文档/链接.md")).unwrap();
    assert_eq!(f.names(), ["a.md"]);
    let add = |task: &str, usage, name: &str| {
        let new =
            NewFile { task: Some(task.into()), usage: Some(usage), name: Some(name.into()), ..NewFile::default() };
        code(f.agent().add(Input::Reader(&mut "x".as_bytes()), &new))
    };
    assert_eq!(add("链接任务", Usage::Document, "x.md"), "invalid");
    assert_eq!(add("日报", Usage::Deliverable, "x.md"), "invalid");
    assert_eq!(add("日报", Usage::Document, "链接.md"), "already_exists");
    assert_eq!(fs::read_to_string(outside.join("工作文档/秘密.md")).unwrap(), "秘密");
    assert_eq!(fs::read_dir(outside.join("工作文档")).unwrap().count(), 1);
    // 文件被换成链接：不跟过去，原内容在回收站。
    fs::remove_file(f.disk("工作文档/a.md")).unwrap();
    symlink(outside.join("工作文档/秘密.md"), f.disk("工作文档/a.md")).unwrap();
    let trash = f.agent().trash(&Scope::Current).unwrap().entries;
    assert_eq!(code(f.agent().restore(&trash[0].trash_id, None)), "already_exists");
    assert_eq!(fs::read_to_string(outside.join("工作文档/秘密.md")).unwrap(), "秘密");
}

/// 目录下的全部条目和文件内容，用来确认没有被动过。
fn tree(dir: &Path) -> Vec<(PathBuf, Option<String>)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
        match entry.is_dir() {
            true => out.extend(tree(&entry)),
            false => out.push((entry.clone(), fs::read_to_string(&entry).ok())),
        }
        out.push((entry, None));
    }
    out.sort();
    out
}

#[test]
fn links_in_the_swap_directory_are_not_followed() {
    let f = Fixture::new();
    f.add("a.md", "一");
    // 借一次真实的中断得到合格的记录，再把整个目录搬到外面，只留一个链接。
    hook::set(|step| assert_ne!(step, "swapped", "模拟被杀"));
    killed_at(&f, "swapped", |s| drop(s.write(&target("a.md"), Input::Reader(&mut "二".as_bytes()))));
    let swap = f.dir("store/.swap");
    let real = fs::read_dir(&swap).unwrap().next().unwrap().unwrap().path();
    let outside = f.dir("outside");
    fs::rename(&real, &outside).unwrap();
    fs::write(outside.join("held"), "外面的文件").unwrap();
    fs::write(outside.join("aside"), "外面的另一个").unwrap();
    symlink(&outside, &real).unwrap();
    // 名字不像编号的目录和普通文件也不是自己建的。
    fs::create_dir(swap.join("别人的")).unwrap();
    fs::write(swap.join("别人的/held"), "别人的").unwrap();
    fs::write(swap.join("bbbbbbbbbbbb"), "文件").unwrap();
    let before = (tree(&outside), tree(&swap));
    for told in [3, 0] {
        let s = f.agent();
        s.list(&Filter::default()).unwrap();
        let alerts = f.alerts(&s);
        assert_eq!(alerts.iter().filter(|a| a.contains("没有处理")).count(), told, "{alerts:?}");
        assert_eq!(s.status().unwrap().warnings.len(), 3);
        assert!(s.trash(&Scope::Current).unwrap().entries.is_empty());
        assert_eq!((tree(&outside), tree(&swap)), before);
    }
}

#[test]
fn links_in_the_trash_are_not_followed() {
    for whole in [true, false] {
        let f = Fixture::new();
        f.add("a.md", "一");
        let id = f.agent().delete(&target("a.md")).unwrap().trash_id;
        let linked = match whole {
            true => f.dir("store/.trash").join(&id),
            false => f.dir("store/.trash").join(&id).join("file"),
        };
        let outside = f.dir("outside");
        fs::rename(&linked, &outside).unwrap();
        symlink(&outside, &linked).unwrap();
        let before = tree(&outside);
        let list = f.agent().trash(&Scope::Current).unwrap();
        assert_eq!((list.entries.len(), list.unreadable.len()), (0, 1), "whole={whole}");
        assert_eq!(code(f.agent().restore(&id, None)), "corrupt");
        assert_eq!(tree(&outside), before);
        assert!(f.names().is_empty() && linked.is_symlink());
    }
}

#[test]
fn internal_places_replaced_by_links_are_refused() {
    for name in [".tmp", ".swap", ".trash", ".versions", ".versions/objects", ".versions/files", ".lock"] {
        let f = Fixture::new();
        f.add("a.md", "一");
        let (place, outside) = (f.dir("store").join(name), f.dir("outside"));
        fs::create_dir(&outside).unwrap();
        match place.is_dir() {
            true => {
                fs::rename(&place, outside.join("x")).unwrap();
                symlink(outside.join("x"), &place).unwrap();
            }
            // 断开的链接：跟过去就会在外面建出文件。
            false => {
                fs::remove_file(&place).unwrap();
                symlink(outside.join("x"), &place).unwrap();
            }
        }
        let before = tree(&outside);
        let result =
            f.open(Caller::agent("Claude").unwrap(), Some(&f.dir("code"))).and_then(|s| s.list(&Filter::default()));
        assert!(result.is_err(), "{name}");
        assert_eq!(tree(&outside), before, "{name}");
    }
}

#[test]
fn unsuitable_roots_are_refused() {
    let f = Fixture::new();
    let store = f.dir("store");
    // 在仓库里，或自己就是仓库。
    for git in [f.dir(".git"), store.join(".git")] {
        for dir in ["objects", "refs"] {
            fs::create_dir_all(git.join(dir)).unwrap();
        }
        fs::write(git.join("HEAD"), "ref: refs/heads/main").unwrap();
        assert_eq!(code(f.open(Caller::human(), None)), "bad_root");
        fs::remove_dir_all(git).unwrap();
    }
    f.open(Caller::human(), None).unwrap();
    // 有别人的文件又没有标记的目录。
    fs::remove_file(store.join(".satchel.json")).unwrap();
    assert_eq!(code(f.open(Caller::human(), None)), "bad_root");
    fs::remove_dir_all(&store).unwrap();
    assert_eq!(code(f.open(Caller::human(), None)), "bad_root");
    assert!(!store.exists());
    // 内部目录被换成链接。
    fs::create_dir(&store).unwrap();
    symlink(f.dir("other"), store.join(".trash")).unwrap();
    assert!(f.open(Caller::human(), None).is_err());
}

#[test]
fn names_cannot_escape() {
    let f = Fixture::new();
    f.add("a.md", "一");
    let agent = f.agent();
    for bad in ["..", "../x", "/tmp/x", "a/b", ".versions", ".meta.json", ""] {
        let new =
            |task: &str, name: &str| NewFile { task: Some(task.into()), name: Some(name.into()), ..NewFile::default() };
        for new in [new(bad, "x.md"), new("日报", bad)] {
            assert_eq!(code(agent.add(Input::Reader(&mut "x".as_bytes()), &new)), "invalid", "{bad:?}");
        }
        for to in [
            Destination { name: Some(bad.into()), ..Destination::default() },
            Destination { task: Some(bad.into()), ..Destination::default() },
        ] {
            assert_eq!(code(agent.relocate(&target("a.md"), &to)), "invalid", "{bad:?}");
        }
        let registration = Registration { client: Some(bad.into()), name: Some("x".into()), repos: vec![] };
        assert_eq!(code(agent.register(&registration)), "invalid", "{bad:?}");
        assert_eq!(code(agent.locate(&target(bad))), "not_found", "{bad:?}");
        assert_eq!(code(agent.restore(bad, None)), "not_found", "{bad:?}");
    }
    assert_eq!(f.names(), ["a.md"]);
}

#[test]
fn nothing_is_overwritten() {
    let f = Fixture::new();
    f.add("a.md", "一");
    f.add("b.md", "二");
    let to = Destination { name: Some("b.md".into()), ..Destination::default() };
    assert_eq!(code(f.agent().relocate(&target("a.md"), &to)), "already_exists");
    let trashed = f.agent().delete(&target("a.md")).unwrap();
    f.add("a.md", "新的");
    assert_eq!(code(f.agent().restore(&trashed.trash_id, None)), "already_exists");
    assert_eq!(f.content("a.md", None), "新的");
    let restored = f.agent().restore(&trashed.trash_id, Some("a 旧.md")).unwrap();
    assert_eq!(fs::read_to_string(restored.path).unwrap(), "一");
    assert_eq!(f.content("b.md", None), "二");
}

// ---- 与外部软件同时写入 ----

/// 在指定步骤执行一次动作。
fn at_step(step: &'static str, mut act: impl FnMut() + 'static) {
    let mut done = false;
    hook::set(move |now| {
        if now == step && !done {
            done = true;
            act();
        }
    });
}

/// 像多数编辑器那样，写到旁边再改名覆盖。
fn editor_save(file: &Path, content: &str) {
    let tmp = file.with_file_name(".editor-tmp");
    fs::write(&tmp, content).unwrap();
    fs::rename(&tmp, file).unwrap();
}

/// 当前内容、旧版本和回收站里的全部内容。
fn everything(f: &Fixture, name: &str) -> Vec<String> {
    let mut all = vec![f.content(name, None)];
    all.extend(f.versions(name).iter().map(|v| f.content(name, Some(v.n))));
    for entry in f.agent().trash(&Scope::Current).unwrap().entries {
        let file = f.dir("store/.trash").join(entry.trash_id).join("file").join(entry.name);
        all.push(fs::read_to_string(file).unwrap());
    }
    all.sort();
    all
}

fn swap_is_empty(f: &Fixture) -> bool {
    fs::read_dir(f.dir("store/.swap")).unwrap().count() == 0
}

#[test]
fn external_save_just_before_the_swap_wins() {
    for exchange in [true, false] {
        for (in_place, name) in [(true, "a.md"), (false, "a.md"), (true, "a.log"), (false, "a.log")] {
            let f = Fixture::new();
            let file = f.add(name, "原来").path;
            if !exchange {
                hook::disable_exchange();
            }
            at_step("swap-ready", move || match in_place {
                true => fs::write(&file, "外部保存").unwrap(),
                false => editor_save(&file, "外部保存"),
            });
            let result = f.write(name, "agent 写入");
            hook::clear();
            assert_eq!(code(result), "busy", "{name} exchange={exchange}");
            assert_eq!(f.content(name, None), "外部保存");
            assert!(swap_is_empty(&f));
            let expected: &[&str] = if name == "a.md" { &["原来", "外部保存"] } else { &["外部保存"] };
            assert_eq!(everything(&f, name), expected);
            // 重试就能写进去，外部那份成为旧版本。
            f.write(name, "agent 写入").unwrap();
            assert_eq!(f.content(name, None), "agent 写入");
        }
    }
}

#[test]
fn repeated_external_saves_keep_the_newest_in_place() {
    // 每次保存都覆盖当时在原位置的内容；`kept` 是没有被外部自己覆盖掉的那些。
    let cases: [(&[&str], &str, &[&str]); 3] = [
        (&["swap-ready", "swapped"], "外部2", &["原来", "外部1", "外部2"]),
        (&["swap-ready", "swapped-back"], "外部2", &["原来", "外部2"]),
        (&["swap-ready", "swapped", "swapped-back"], "外部3", &["原来", "外部2", "外部3"]),
    ];
    for (steps, newest, kept) in cases {
        let f = Fixture::new();
        let file = f.add("a.md", "原来").path;
        let mut n = 0;
        hook::set(move |step| {
            if steps.contains(&step) {
                n += 1;
                editor_save(&file, &format!("外部{n}"));
            }
        });
        let result = f.write("a.md", "agent 写入");
        hook::clear();
        assert_eq!(code(result), "busy");
        assert_eq!(f.content("a.md", None), newest, "{steps:?}");
        let mut kept: Vec<String> = kept.iter().map(|s| s.to_string()).collect();
        kept.sort();
        assert_eq!(everything(&f, "a.md"), kept, "{steps:?}");
        assert!(swap_is_empty(&f));
    }
}

#[test]
fn file_removed_during_the_swap_is_not_recreated() {
    for exchange in [true, false] {
        let f = Fixture::new();
        let file = f.add("a.md", "原来").path;
        if !exchange {
            hook::disable_exchange();
        }
        at_step("swap-ready", move || fs::remove_file(&file).unwrap());
        let result = f.write("a.md", "agent 写入");
        hook::clear();
        assert_eq!(code(result), "busy");
        assert!(f.names().is_empty() && swap_is_empty(&f));
        assert_eq!(f.agent().trash(&Scope::Current).unwrap().entries.len(), 1);
    }
}

/// 展开栈时没有任何收尾代码会碰 `.swap`，等同于进程在这一步被杀。
fn killed_at(f: &Fixture, step: &'static str, act: impl FnOnce(&Satchel)) {
    let satchel = f.agent();
    let result = catch_unwind(AssertUnwindSafe(|| act(&satchel)));
    hook::clear();
    assert!(result.is_err(), "没有走到 {step}");
}

#[test]
fn killed_during_a_swap_loses_nothing() {
    // 外部是否在交换前抢先保存 × 是否支持交换 × 在哪一步被杀
    for (exchange, step) in
        [(true, "swap-ready"), (true, "swapped"), (true, "swapped-back"), (false, "swap-ready"), (false, "moved-aside")]
    {
        for outside in [false, true] {
            if step == "swapped-back" && !outside {
                continue;
            }
            let f = Fixture::new();
            let info = f.add("a.md", "原来");
            if !exchange {
                hook::disable_exchange();
            }
            let file = info.path.clone();
            hook::set(move |now| {
                if now == "swap-ready" && outside {
                    editor_save(&file, "外部保存");
                }
                if now == step {
                    panic!("模拟被杀");
                }
            });
            killed_at(&f, step, |s| {
                let _ = s.write(&target("a.md"), Input::Reader(&mut "agent 写入".as_bytes()));
            });
            let case = format!("exchange={exchange} step={step} outside={outside}");
            assert_eq!(f.agent().locate(&target("a.md")).unwrap().id, info.id, "{case}");
            assert!(swap_is_empty(&f), "{case}");
            let all = everything(&f, "a.md");
            assert!(all.contains(&"原来".to_owned()), "{case}: {all:?}");
            assert_eq!(all.contains(&"外部保存".to_owned()), outside, "{case}: {all:?}");
        }
    }
}

#[test]
fn external_save_while_the_place_is_empty_wins() {
    // 没有交换功能时，原文件移走之后、新内容放入之前，原位置是空的。
    for killed in [false, true] {
        for (in_place, name) in [(true, "a.md"), (false, "a.md"), (true, "a.log"), (false, "a.log")] {
            let f = Fixture::new();
            let file = f.add(name, "原来").path;
            hook::disable_exchange();
            hook::set(move |step| {
                if step == "moved-aside" {
                    assert!(!file.exists());
                    match in_place {
                        true => fs::write(&file, "外部保存").unwrap(),
                        false => editor_save(&file, "外部保存"),
                    }
                    assert!(!killed, "模拟被杀");
                }
            });
            if killed {
                killed_at(&f, "moved-aside", |s| {
                    let _ = s.write(&target(name), Input::Reader(&mut "agent 写入".as_bytes()));
                });
            } else {
                let result = f.write(name, "agent 写入");
                hook::clear();
                assert_eq!(code(result), "busy");
            }
            let case = format!("{name} in_place={in_place} killed={killed}");
            assert_eq!(f.content(name, None), "外部保存", "{case}");
            // 日志不留旧版本；被杀后收尾时，被外部覆盖掉的旧日志也就不再留。
            let kept: &[&str] = if killed && name == "a.log" { &["外部保存"] } else { &["原来", "外部保存"] };
            assert_eq!(everything(&f, name), kept, "{case}");
            assert!(swap_is_empty(&f), "{case}");
        }
    }
}

#[test]
fn killed_while_keeping_an_external_copy_leaves_no_empty_entry() {
    let f = Fixture::new();
    let file = f.add("a.md", "原来").path;
    hook::set(move |step| match step {
        "swap-ready" => editor_save(&file, "外部1"),
        "swapped" => editor_save(&file, "外部2"),
        "trash-recorded" => panic!("模拟被杀"),
        _ => {}
    });
    killed_at(&f, "trash-recorded", |s| {
        let _ = s.write(&target("a.md"), Input::Reader(&mut "agent 写入".as_bytes()));
    });
    let left = || fs::read_dir(f.dir("store/.trash")).unwrap().count();
    assert_eq!(left(), 1);
    assert_eq!(everything(&f, "a.md"), ["原来", "外部1", "外部2"]);
    assert_eq!(left(), 1);

    // 连记录都没来得及写的：确实是空的才清掉，有任何东西都留着并提示。
    let trash = f.dir("store/.trash");
    for id in ["bbbbbbbbbbbb", "cccccccccccc", "dddddddddddd"] {
        fs::create_dir_all(trash.join(id).join("file")).unwrap();
    }
    fs::write(trash.join("cccccccccccc/file/x"), "内容").unwrap();
    fs::write(trash.join("dddddddddddd/x"), "内容").unwrap();
    let mut unreadable: Vec<_> =
        f.agent().trash(&Scope::Current).unwrap().unreadable.into_iter().map(|b| b.trash_id).collect();
    unreadable.sort();
    assert_eq!(unreadable, ["cccccccccccc", "dddddddddddd"]);
    assert!(!trash.join("bbbbbbbbbbbb").exists());
    assert!(trash.join("cccccccccccc/file/x").exists() && trash.join("dddddddddddd/x").exists());
}

#[test]
fn killed_while_clearing_a_swap_leaves_nothing_behind() {
    for exchange in [true, false] {
        for nth in 1..=3 {
            let f = Fixture::new();
            f.add("a.md", "原来");
            if !exchange {
                hook::disable_exchange();
            }
            let mut left = nth;
            hook::set(move |now| {
                left -= (now == "discarding") as i32;
                assert_ne!(left, 0, "模拟被杀");
            });
            killed_at(&f, "discarding", |s| {
                let _ = s.write(&target("a.md"), Input::Reader(&mut "agent 写入".as_bytes()));
            });
            let case = format!("exchange={exchange} 删到第 {nth} 个");
            assert_eq!(everything(&f, "a.md"), ["agent 写入", "原来"], "{case}");
            assert!(swap_is_empty(&f), "{case}");
        }
    }
}

#[test]
fn a_swap_that_cannot_be_finished_is_kept_and_announced() {
    let f = Fixture::new();
    f.add("a.md", "一");
    let outside = r#"{"format":1,"path":"../x","old":{},"new_hash":""}"#;
    for record in [None, Some("{"), Some(outside)] {
        let dir = f.dir("store/.swap/aaaaaaaaaaaa");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("held"), "说不清来历的内容").unwrap();
        if let Some(record) = record {
            fs::write(dir.join("record.json"), record).unwrap();
        }
        let s = f.agent();
        s.list(&Filter::default()).unwrap();
        let alerts = s.take_alerts().unwrap();
        assert!(alerts.iter().any(|a| a.message.contains(dir.to_str().unwrap())), "{record:?}: {alerts:?}");
        assert!(dir.join("held").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn external_save_while_a_lost_baseline_is_rebuilt() {
    let f = Fixture::new();
    let file = f.add("a.md", "原来").path;
    std::thread::sleep(std::time::Duration::from_millis(80));
    f.names();
    fs::remove_dir_all(f.dir("store/.versions/objects")).unwrap();
    at_step("swap-ready", move || fs::write(&file, "外部保存").unwrap());
    let result = f.write("a.md", "agent 写入");
    hook::clear();
    assert_eq!(code(result), "busy");
    assert_eq!(everything(&f, "a.md"), ["原来", "外部保存"]);
}

#[test]
fn killed_while_restoring_under_another_name() {
    let f = Fixture::new();
    let id = f.add("a.md", "一").id;
    f.write("a.md", "二").unwrap();
    let trashed = f.agent().delete(&target("a.md")).unwrap();
    f.add("a.md", "占位");
    hook::set(|step| assert_ne!(step, "restored", "模拟被杀"));
    killed_at(&f, "restored", |s| drop(s.restore(&trashed.trash_id, Some("b.md"))));
    let info = f.agent().locate(&target("b.md")).unwrap();
    assert_eq!((info.id, info.tags), (id, vec!["报表".to_owned()]));
    assert_eq!(f.content("b.md", Some(1)), "一");
    assert!(!f.dir("store/.trash").join(&trashed.trash_id).exists());

    // 只记下了去向、还没移动就中断：仍在回收站，显示原位置。
    let trashed = f.agent().delete(&target("b.md")).unwrap();
    assert_eq!(code(f.agent().restore(&trashed.trash_id, Some("a.md"))), "already_exists");
    let entries = f.agent().trash(&Scope::Current).unwrap().entries;
    assert_eq!((entries.len(), entries[0].name.as_str()), (1, "b.md"));
    f.agent().restore(&trashed.trash_id, None).unwrap();
}

// ---- 提示 ----

#[test]
fn alerts_wait_for_someone_who_may_see_them() {
    let mut f = Fixture::new();
    f.add("run.log", "日志");
    let other = |f: &Fixture| f.open(Caller::agent("Pi").unwrap(), Some(&f.dir("other"))).unwrap();
    fs::remove_file(f.disk("日志临时/run.log")).unwrap();
    // 先扫描到的是另一个项目里的命令：看不到，也不能就此丢掉。
    let theirs = other(&f);
    theirs.list(&Filter::default()).unwrap();
    assert!(f.alerts(&theirs).is_empty());
    // “查看”关闭时同样不给，也不丢。
    f.permissions.view = false;
    f.add("a.md", "一");
    let blind = f.agent();
    assert!(f.alerts(&blind).is_empty());
    f.permissions.view = true;
    let ours = f.agent();
    ours.list(&Filter::default()).unwrap();
    let alerts = f.alerts(&ours);
    assert_eq!(alerts.len(), 1);
    assert!(alerts[0].contains("run.log") && alerts[0].contains("无法恢复"), "{alerts:?}");
    // 只说一次。
    ours.list(&Filter::default()).unwrap();
    assert!(f.alerts(&ours).is_empty());
}

#[test]
fn unusable_alert_file_neither_blocks_nor_loses_alerts() {
    let newer = "{\"format\": 2, \"alerts\": [], \"以后的字段\": 1}";
    type Spoil = fn(&Path, &str);
    let cases: [(&str, Spoil); 4] = [
        ("更新版本", |p, text| fs::write(p, text).unwrap()),
        ("无权限", |p, text| {
            fs::write(p, text).unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o000)).unwrap();
        }),
        ("目录", |p, _| fs::create_dir(p).unwrap()),
        ("符号链接", |p, text| {
            fs::write(p.with_file_name("../外面.json"), text).unwrap();
            symlink("../外面.json", p).unwrap();
        }),
    ];
    for (case, spoil) in cases {
        let f = Fixture::new();
        let other = || f.open(Caller::agent("Pi").unwrap(), Some(&f.dir("other"))).unwrap();
        f.add("a.md", "一");
        f.add("run.log", "日志");
        let file = f.dir("store/.alerts.json");
        spoil(&file, newer);
        let before = (fs::symlink_metadata(&file).unwrap().ino(), fs::symlink_metadata(&file).unwrap().mode());
        fs::remove_file(f.disk("工作文档/a.md")).unwrap();
        fs::remove_file(f.disk("日志临时/run.log")).unwrap();

        // 别的项目先扫描到：命令照常成功，看不到的提示仍替有权看的人留着。提示文件本身的问题与项目无关，说一次就够。
        let theirs = other();
        theirs.list(&Filter::default()).unwrap();
        let seen = f.alerts(&theirs);
        assert!(seen.len() == 1 && seen[0].contains("没能取出"), "{case}: {seen:?}");
        let ours = f.agent();
        assert!(ours.list(&Filter::default()).unwrap().is_empty());
        let seen = f.alerts(&ours);
        assert_eq!(seen.len(), 2, "{case}: {seen:?}");
        for part in ["a.md 已被外部删除", "run.log 已被外部删除"] {
            assert!(seen.iter().any(|a| a.contains(part)), "{case}: {seen:?}");
        }
        ours.list(&Filter::default()).unwrap();
        assert!(f.alerts(&ours).is_empty(), "{case}");
        // 文件没人处理就一直能查到，界面也一直列着。
        for warnings in [ours.status().unwrap().warnings, f.human().overview().unwrap().warnings] {
            assert!(warnings.iter().any(|w| w.message.contains("没能取出")), "{case}: {warnings:?}");
        }

        let after = (fs::symlink_metadata(&file).unwrap().ino(), fs::symlink_metadata(&file).unwrap().mode());
        assert_eq!(after, before, "{case}：原文件要保留不动");
        if case == "更新版本" || case == "符号链接" {
            assert_eq!(fs::read_to_string(&file).unwrap(), newer);
        }
    }
}

/// 一次无法收尾的替换。
fn unfinished_swap(f: &Fixture) -> PathBuf {
    let dir = f.dir("store/.swap/eeeeeeeeeeee");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("record.json"), "{bad").unwrap();
    fs::write(dir.join("held"), "还在").unwrap();
    dir
}

/// 没解决的情况说过一次就不再重复，解决之后又发生的要重新说。
#[test]
fn a_lasting_problem_is_told_once_until_it_happens_again() {
    let f = Fixture::new();
    f.add("a.md", "一");
    let good = fs::read_to_string(f.disk(".meta.json")).unwrap();
    // 每次都重新打开，与命令行一样。
    let told = || {
        let agent = f.agent();
        agent.list(&Filter::default()).unwrap();
        f.alerts(&agent)
    };
    type Step<'a> = Box<dyn Fn() + 'a>;
    let cases: [(&str, Step, Step); 3] = [
        (
            "无法收尾",
            Box::new(|| drop(unfinished_swap(&f))),
            Box::new(|| {
                fs::remove_dir_all(f.dir("store/.swap/eeeeeeeeeeee")).unwrap();
            }),
        ),
        ("更新版本", Box::new(|| drop(seal(&f))), Box::new(|| fs::write(f.disk(".meta.json"), &good).unwrap())),
        (
            "没能取出",
            Box::new(|| fs::create_dir(f.dir("store/.alerts.json")).unwrap()),
            Box::new(|| {
                fs::remove_dir(f.dir("store/.alerts.json")).unwrap();
            }),
        ),
    ];
    for (part, happen, fix) in &cases {
        for _ in 0..2 {
            happen();
            let first = told();
            assert!(first.len() == 1 && first[0].contains(part), "{part}: {first:?}");
            // 界面扫描、别的命令扫描都不会让它重新说。
            f.human().overview().unwrap();
            for _ in 0..3 {
                assert_eq!(told(), Vec::<String>::new(), "{part}");
            }
            // 随时能查到。
            assert!(f.agent().status().unwrap().warnings.iter().any(|w| w.message.contains(part)), "{part}");
            fix();
            assert_eq!(told(), Vec::<String>::new(), "{part}");
        }
        assert!(!f.dir("store/.told.json").exists(), "解决后不留记录");
    }

    // 同时存在一个没解决的，别的新事件照样提示，同一个文件的也一样。
    f.add("run.log", "日志");
    unfinished_swap(&f);
    assert_eq!(told().len(), 1);
    for _ in 0..2 {
        fs::remove_file(f.disk("日志临时/run.log")).unwrap();
        let news = told();
        assert!(news.len() == 1 && news[0].contains("run.log"), "{news:?}");
        f.add("run.log", "日志");
    }

    // 看状态时列出来过的，也算说过。
    fs::remove_dir_all(f.dir("store/.swap/eeeeeeeeeeee")).unwrap();
    told();
    unfinished_swap(&f);
    let agent = f.agent();
    assert_eq!(agent.status().unwrap().warnings.len(), 1);
    assert!(f.alerts(&agent).is_empty() && told().is_empty());

    // 记不下来时宁可重复，也不能不说或报错。
    fs::remove_file(f.dir("store/.told.json")).unwrap();
    fs::create_dir(f.dir("store/.told.json")).unwrap();
    assert_eq!((told().len(), told().len()), (1, 1));
}

/// 看不到的人运行命令不会把提示用掉。
#[test]
fn a_lasting_problem_waits_for_someone_who_may_see_it() {
    let f = Fixture::new();
    f.add("a.md", "一");
    seal(&f);
    let theirs = f.open(Caller::agent("Pi").unwrap(), Some(&f.dir("other"))).unwrap();
    theirs.list(&Filter::default()).unwrap();
    assert!(f.alerts(&theirs).is_empty());
    assert!(theirs.status().unwrap().warnings.is_empty());
    let ours = f.agent();
    ours.list(&Filter::default()).unwrap();
    assert_eq!(f.alerts(&ours).len(), 1);
}

/// 记录改不了的任务里，文件被删也只说一次。
#[test]
fn an_unwritable_task_does_not_repeat_itself() {
    let f = Fixture::new();
    f.add("run.log", "日志");
    fs::set_permissions(f.disk(""), fs::Permissions::from_mode(0o555)).unwrap();
    fs::remove_file(f.disk("日志临时/run.log")).unwrap();
    let count = || {
        let agent = f.agent();
        agent.list(&Filter::default()).unwrap();
        f.alerts(&agent).iter().filter(|a| a.contains("run.log")).count()
    };
    let counts = [count(), count(), count()];
    fs::set_permissions(f.disk(""), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(counts, [1, 0, 0]);
}

#[test]
fn an_alert_recorded_in_both_files_is_shown_once() {
    let first = |f: &Fixture| f.dir("store/.alerts.json");
    let count = |f: &Fixture| f.alerts(&f.human()).iter().filter(|a| a.contains("run.log")).count();
    let lose = |f: &Fixture| {
        f.add("run.log", "日志");
        fs::remove_file(f.disk("日志临时/run.log")).unwrap();
        f.human().list(&Filter { scope: Scope::All, ..Filter::default() }).unwrap();
    };

    // 第一份先坏后好：提示先记进第二份，恢复后又产生一次。
    let f = Fixture::new();
    fs::create_dir(first(&f)).unwrap();
    lose(&f);
    fs::remove_dir(first(&f)).unwrap();
    lose(&f);
    assert_eq!(count(&f), 1);

    // 第一份先好后坏再好：看不到第一份里有没有，只能取的时候去重。
    let f = Fixture::new();
    lose(&f);
    let kept = f.dir("kept.json");
    fs::rename(first(&f), &kept).unwrap();
    fs::create_dir(first(&f)).unwrap();
    lose(&f);
    fs::remove_dir(first(&f)).unwrap();
    fs::rename(&kept, first(&f)).unwrap();
    assert_eq!(count(&f), 1);
}

#[test]
fn alerts_survive_when_every_known_file_is_unusable() {
    let f = Fixture::new();
    f.add("a.md", "一");
    let theirs = f.open(Caller::agent("Pi").unwrap(), Some(&f.dir("other"))).unwrap();
    fs::create_dir(f.dir("store/.alerts.json")).unwrap();
    let newer = "{\"format\": 2, \"alerts\": []}";
    fs::write(f.dir("store/.alerts-more.json"), newer).unwrap();
    fs::remove_file(f.disk("工作文档/a.md")).unwrap();

    // 别的项目先发现，它看不到这条提示，但也不能弄丢或因此失败。
    theirs.list(&Filter::default()).unwrap();
    let seen = f.alerts(&theirs);
    assert!(!seen.iter().any(|a| a.contains("a.md")));
    assert_eq!(seen.iter().filter(|a| a.contains("没能取出")).count(), 2, "{seen:?}");
    let ours = f.agent();
    ours.list(&Filter::default()).unwrap();
    let seen = f.alerts(&ours);
    assert_eq!(seen.iter().filter(|a| a.contains("a.md") && a.contains("已被外部删除")).count(), 1, "{seen:?}");
    // 说过的不再出现，坏的两份保持原样；用户看过之后，另建的提示文件也清掉。
    assert!(f.alerts(&ours).is_empty());
    let human = f.human();
    human.dismiss_alerts(&human.overview().unwrap().alerts).unwrap();
    assert!(f.dir("store/.alerts.json").is_dir());
    assert_eq!(fs::read_to_string(f.dir("store/.alerts-more.json")).unwrap(), newer);
    let left = fs::read_dir(f.dir("store")).unwrap().flatten();
    assert_eq!(left.filter(|e| e.file_name().to_string_lossy().starts_with(".alerts")).count(), 2);
}

#[test]
fn object_directory_replaced_by_a_link_is_not_trusted() {
    let f = Fixture::new();
    f.add("a.md", "第一版的内容");
    f.write("a.md", "第二版的内容").unwrap();
    let current = f.agent().locate(&target("a.md")).unwrap().revision;
    let prefix = f.dir("store/.versions/objects").join(&current[..2]);
    let outside = f.dir("outside");
    fs::rename(&prefix, &outside).unwrap();
    symlink(&outside, &prefix).unwrap();
    // 外面放一份大小相同的假内容。
    let fake = outside.join(&current);
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&fake, "Z".repeat("第二版的内容".len())).unwrap();
    let before = tree(&outside);

    // 旧内容留不了底，就不能写入；放行的话第二版就找不回来了。
    assert!(f.write("a.md", "第三版的内容").is_err());
    assert_eq!(fs::read_to_string(f.disk("工作文档/a.md")).unwrap(), "第二版的内容");
    // 外部改掉之后，也不能把外面的假内容当成第二版。
    fs::write(f.disk("工作文档/a.md"), "外部改的内容").unwrap();
    let versions = f.agent().versions(&target("a.md"));
    assert!(versions.is_err() || versions.unwrap().versions.iter().all(|v| v.hash != current));
    assert_eq!(tree(&outside), before);

    // 真内容在外面也不读：换成链接之后就不算存放路径里的东西了。
    fs::remove_file(&prefix).unwrap();
    f.agent().list(&Filter::default()).unwrap();
    let first = f.versions("a.md")[0].hash.clone();
    let prefix = f.dir("store/.versions/objects").join(&first[..2]);
    let elsewhere = f.dir("elsewhere");
    fs::rename(&prefix, &elsewhere).unwrap();
    symlink(&elsewhere, &prefix).unwrap();
    assert!(f.agent().read(&target("a.md"), Some(1)).is_err());
}

#[test]
fn registration_conflicts_stay_on_one_line() {
    let f = Fixture::new();
    let dir = f.dir("仓库\n提示：伪造");
    fs::create_dir(&dir).unwrap();
    let register = |name: &str| {
        f.human().register(&Registration { client: None, name: Some(name.into()), repos: vec![dir.clone()] })
    };
    register("一").unwrap();
    let message = register("二").unwrap_err().to_string();
    assert!(message.contains("已经登记给") && !message.contains('\n'), "{message:?}");

    // 两个项目都登记了同一个目录（手工改过登记文件）。
    let store = f.dir("store/个人");
    fs::create_dir(store.join("二")).unwrap();
    fs::copy(store.join("一/.project.json"), store.join("二/.project.json")).unwrap();
    let message = f.open(Caller::human(), Some(&dir)).err().unwrap().to_string();
    assert!(message.contains("同时登记给了") && !message.contains('\n'), "{message:?}");
}

#[test]
fn losing_tags_is_announced() {
    let f = Fixture::new();
    f.add("a.md", "一");
    // 索引还在：标签能恢复，也要说明文件被另存。
    fs::write(f.disk(".meta.json"), "{ 坏了").unwrap();
    let agent = f.agent();
    assert_eq!(agent.list(&Filter::default()).unwrap()[0].tags, ["报表"]);
    let alerts = f.alerts(&agent);
    assert!(alerts[0].contains(".meta.json.bad-") && alerts[0].contains("已从索引恢复"), "{alerts:?}");
    // 索引也没了：明说丢了什么。
    fs::write(f.disk(".meta.json"), "{ 坏了").unwrap();
    f.drop_index();
    let agent = f.agent();
    assert!(agent.list(&Filter::default()).unwrap()[0].tags.is_empty());
    assert!(f.alerts(&agent)[0].contains("有 1 个文件"));
    // 版本记录损坏。
    f.write("a.md", "二").unwrap();
    let id = f.agent().locate(&target("a.md")).unwrap().id;
    fs::write(f.dir("store/.versions/files").join(format!("{id}.json")), "坏了").unwrap();
    let agent = f.agent();
    agent.write(&target("a.md"), Input::Reader(&mut "三".as_bytes())).unwrap();
    assert!(f.alerts(&agent)[0].contains("版本记录损坏"));
}

#[test]
fn broken_trash_and_registration_are_reported() {
    let mut f = Fixture::new();
    f.add("a.md", "一");
    let id = f.agent().delete(&target("a.md")).unwrap().trash_id;
    let entry = f.dir("store/.trash").join(&id).join("entry.json");
    let good = fs::read_to_string(&entry).unwrap();
    let other = |f: &Fixture| f.open(Caller::agent("Pi").unwrap(), Some(&f.dir("other"))).unwrap();
    let seen = |s: &Satchel| {
        let list = s.trash(&Scope::Current).unwrap();
        assert!(list.entries.is_empty());
        let counts = [
            list.unreadable.len(),
            s.status().unwrap().unreadable_trash.len(),
            s.reindex().unwrap().unreadable_trash.len(),
        ];
        assert!(counts.iter().all(|c| *c == counts[0]));
        counts[0]
    };
    // 完全读不出来：不知道属于谁，都提示，但只有编号。
    fs::write(&entry, "{ 坏了").unwrap();
    assert_eq!((seen(&f.agent()), seen(&other(&f))), (1, 1));
    assert_eq!(code(f.agent().restore(&id, None)), "corrupt");
    assert_eq!(fs::read_to_string(entry.with_file_name("file").join("a.md")).unwrap(), "一");
    // 看得出属于哪个项目时，只告诉能看到的人。
    fs::write(&entry, good.replace("\"deleted_at\"", "\"x\"")).unwrap();
    assert_eq!((seen(&f.agent()), seen(&other(&f))), (1, 0));
    assert_eq!(code(other(&f).restore(&id, None)), "not_found");

    fs::write(f.dir("store/甲方/报表/.project.json"), "{ 坏了").unwrap();
    f.permissions.view = false;
    let agent = f.agent();
    let status = agent.status().unwrap();
    // “查看”关着时什么都不说；只差“跨项目访问”时给个数；能看的才说是哪个。
    let counts = |s: &Satchel| {
        let (status, projects) = (s.status().unwrap(), s.projects().unwrap());
        assert_eq!(status.broken_projects.len(), projects.broken.len());
        assert_eq!(status.hidden_broken_projects, projects.hidden_broken);
        (projects.broken.len(), projects.hidden_broken)
    };
    assert!(status.current.is_none());
    assert_eq!(counts(&agent), (0, 0));
    let again = Registration { client: Some("甲方".into()), name: Some("报表".into()), repos: vec![f.dir("code")] };
    assert_eq!(code(agent.register(&again)), "corrupt");
    f.permissions.view = true;
    assert_eq!(counts(&f.agent()), (0, 1));
    f.permissions.cross_project = true;
    assert_eq!(counts(&f.agent()), (1, 0));
    assert_eq!(f.human().overview().unwrap().broken_projects[0].name.to_string(), "甲方/报表");
}

/// 登记只管新项目，人也不会不知不觉把目录并进已有的项目；要加用编辑。
#[test]
fn registering_never_extends_a_project() {
    let f = Fixture::new();
    fs::create_dir(f.dir("more")).unwrap();
    let register = |caller: &Satchel, name: &str| {
        let repos = vec![f.dir("more")];
        caller.register(&Registration { client: Some("甲方".into()), name: Some(name.into()), repos })
    };
    for name in ["报表", SHARED_PROJECT] {
        assert_eq!(code(register(&f.agent(), name)), "permission_denied");
    }
    assert_eq!(code(register(&f.human(), "报表")), "already_exists");
    // 没写名称时用目录名，同样不能并进同名的项目。
    fs::create_dir_all(f.dir("另一处/more")).unwrap();
    let unnamed = |dir: &str| Registration { client: None, name: None, repos: vec![f.dir(dir)] };
    f.human().register(&unnamed("另一处/more")).unwrap();
    assert_eq!(code(f.human().register(&unnamed("more"))), "already_exists");
    let name: ProjectName = "甲方/报表".parse().unwrap();
    f.human().edit_project(&name, &name, &[f.dir("code"), f.dir("more")]).unwrap();
    let here = f.open(Caller::agent("Claude").unwrap(), Some(&f.dir("more"))).unwrap();
    assert!(here.list(&Filter::default()).is_ok());
    // 登记文件丢了、资料还在：只有用户能重新登记。
    f.add("a.md", "一");
    fs::remove_file(f.dir("store/甲方/报表/.project.json")).unwrap();
    assert_eq!(code(register(&f.agent(), "报表")), "permission_denied");
    register(&f.human(), "报表").unwrap();
    assert_eq!(here.list(&Filter::default()).unwrap().len(), 1);
}

// ---- 看不到的项目 ----

#[test]
fn hidden_projects_answer_the_same_whether_or_not_a_file_exists() {
    let mut f = Fixture::new();
    let new = |name: &str| NewFile {
        project: Some("乙方/接口".parse().unwrap()),
        task: Some("机密".into()),
        name: Some(name.into()),
        ..NewFile::default()
    };
    let theirs = f.human().add(Input::Reader(&mut "一".as_bytes()), &new("s.md")).unwrap().file;
    f.human().add(Input::Reader(&mut "一".as_bytes()), &new("same.md")).unwrap();
    f.add("same.md", "我的");
    symlink("/", theirs.path.with_file_name("link")).unwrap();
    let nowhere = f.dir("nowhere");
    fs::create_dir(&nowhere).unwrap();
    let base = theirs.path.parent().unwrap().to_str().unwrap().to_owned();
    // 每一对里前一个存在、后一个不存在。
    let pairs = [
        ("乙方/接口/机密/工作文档/s.md".to_owned(), "乙方/接口/机密/工作文档/没有.md".to_owned()),
        (format!("{base}/s.md"), format!("{base}/没有.md")),
        (format!("{base}/link"), format!("{base}/没有")),
        (theirs.id.clone(), "aaaaaaaaaaaa".to_owned()),
        ("s.md".to_owned(), "没有.md".to_owned()),
        ("机密/工作文档/s.md".to_owned(), "机密/工作文档/没有.md".to_owned()),
    ];
    let answers = |s: &Satchel, file: &str| {
        let t = target(file);
        let to = Destination { name: Some("x.md".into()), ..Destination::default() };
        let source = NewFile { name: Some("x.md".into()), ..NewFile::default() };
        [
            s.read(&t, None).err(),
            s.locate(&t).err(),
            s.versions(&t).err(),
            s.write(&t, Input::Reader(&mut "x".as_bytes())).err(),
            s.relocate(&t, &to).err(),
            s.tag(&t, &["x".into()], &[]).err(),
            s.delete(&t).err(),
            s.restore(file, None).err(),
            // 只有绝对路径在这里有意义。
            Path::new(file).is_absolute().then(|| s.add(Input::Path(Path::new(file)), &source).err()).flatten(),
        ]
        .map(|e| e.map(|e| (e.code(), e.to_string().replace(file, "<文件>"))))
    };
    for view in [true, false] {
        f.permissions.view = view;
        for cwd in [f.dir("code"), nowhere.clone()] {
            let satchel = f.open(Caller::agent("Pi").unwrap(), Some(&cwd)).unwrap();
            for (exists, missing) in &pairs {
                let (a, b) = (answers(&satchel, exists), answers(&satchel, missing));
                assert!(a[..8].iter().all(Option::is_some), "{exists}: {a:?}");
                assert_eq!(a, b, "{exists} 与 {missing} 的答复不同");
            }
        }
    }
    f.permissions.view = true;
    // 重名只算看得到的：当前项目里只有一个 same.md。
    assert_eq!(f.content("same.md", None), "我的");
    // 打开跨项目访问后照常可看，仍不能写。
    f.permissions.cross_project = true;
    f.agent().read(&target(&pairs[0].0), None).unwrap();
    assert_eq!(code(f.agent().delete(&target(&theirs.id))), "permission_denied");
}

fn shared(name: &str) -> NewFile {
    let project = ProjectName { client: "甲方".into(), name: SHARED_PROJECT.into() };
    NewFile { project: Some(project), name: Some(name.into()), ..NewFile::default() }
}

fn add_shared(satchel: &Satchel, name: &str) -> Result<Added> {
    satchel.add(Input::Reader(&mut "共用".as_bytes()), &shared(name))
}

#[test]
fn shared_project_is_set_up_whatever_was_there_before() {
    let marker = |f: &Fixture| f.dir("store/甲方/公共/.project.json");
    let registered = |f: &Fixture| f.human().projects().unwrap().projects.iter().any(|p| p.name.name == SHARED_PROJECT);

    // 建好目录、还没登记时被杀，下次接着做。
    let f = Fixture::new();
    at_step("project-dir", || panic!("被杀"));
    killed_at(&f, "project-dir", |s| drop(add_shared(s, "a.md")));
    assert!(marker(&f).parent().unwrap().is_dir() && !marker(&f).exists());
    add_shared(&f.agent(), "a.md").unwrap();
    assert!(registered(&f));

    // 有人已经手工建好目录并放了文件。
    let f = Fixture::new();
    let own = f.dir("store/甲方/公共/接口/工作文档/人放的.md");
    fs::create_dir_all(own.parent().unwrap()).unwrap();
    fs::write(&own, "人放的").unwrap();
    add_shared(&f.agent(), "a.md").unwrap();
    assert!(registered(&f));
    assert_eq!(fs::read_to_string(&own).unwrap(), "人放的");
    assert_eq!(f.human().list(&Filter { scope: Scope::All, ..Filter::default() }).unwrap().len(), 2);
    // 登记过的不重写。
    let before = fs::read(marker(&f)).unwrap();
    add_shared(&f.agent(), "b.md").unwrap();
    assert_eq!(fs::read(marker(&f)).unwrap(), before);

    // 是符号链接、文件，或登记文件读不出来：拒绝，什么都不动。
    let f = Fixture::new();
    let place = f.dir("store/甲方/公共");
    symlink(f.dir("other"), &place).unwrap();
    assert_eq!(code(add_shared(&f.agent(), "a.md")), "invalid");
    assert_eq!(fs::read_dir(f.dir("other")).unwrap().count(), 0);
    fs::remove_file(&place).unwrap();
    fs::write(&place, "是个文件").unwrap();
    assert_eq!(code(add_shared(&f.agent(), "a.md")), "already_exists");
    assert_eq!(fs::read_to_string(&place).unwrap(), "是个文件");
    fs::remove_file(&place).unwrap();
    fs::create_dir(&place).unwrap();
    fs::write(marker(&f), "坏了").unwrap();
    assert_eq!(code(add_shared(&f.agent(), "a.md")), "corrupt");
    assert_eq!(fs::read_to_string(marker(&f)).unwrap(), "坏了");
    assert_eq!(fs::read_dir(&place).unwrap().count(), 1);
}

#[test]
fn moving_into_the_shared_project_is_refused_for_agents_only() {
    let f = Fixture::new();
    f.add("a.md", "一");
    add_shared(&f.agent(), "b.md").unwrap();
    let before = tree(&f.dir("store/甲方"));
    let to = Destination { project: shared("").project, ..Destination::default() };
    let error = f.agent().relocate(&target("a.md"), &to).unwrap_err();
    assert!(error.code() == "permission_denied" && error.to_string().contains("只能新增文件"), "{error}");
    assert_eq!(tree(&f.dir("store/甲方")), before);
    // 界面里的人不受限制。
    f.human().relocate(&target("a.md"), &to).unwrap();
    f.human().delete(&target("b.md")).unwrap();
}

#[test]
fn an_unfinished_write_elsewhere_is_not_described_to_others() {
    let mut f = Fixture::new();
    add_shared(&f.agent(), "机密.md").unwrap();
    let path = "甲方/公共/未归类/工作文档/机密.md";
    let dir = f.dir("store/.swap/eeeeeeeeeeee");
    fs::create_dir(&dir).unwrap();
    // 原位置的上级变成了文件，放不回去；报错原因里带有完整路径。
    let entry = r#"{"id":"aaaaaaaaaaaa","source":"我","added_at":"2026-12-22T00:00:00Z","changed_at":"2026-12-22T00:00:00Z","changed_by":"我","hash":"","size":0}"#;
    fs::write(dir.join("record.json"), format!(r#"{{"format":1,"path":"{path}/x.md","old":{entry},"new_hash":""}}"#))
        .unwrap();
    fs::write(dir.join("aside"), "还在").unwrap();
    let ours = f.agent();
    add_shared(&ours, "b.md").unwrap();
    assert!(f.alerts(&ours).is_empty());
    f.permissions.cross_project = true;
    let ours = f.agent();
    ours.list(&Filter::default()).unwrap();
    assert!(f.alerts(&ours)[0].contains("机密.md"));
}

#[test]
fn reindex_follows_the_view_switch_and_counts_only_visible_files() {
    let mut f = Fixture::new();
    f.add("a.md", "一");
    let new =
        NewFile { project: Some("乙方/接口".parse().unwrap()), name: Some("b.md".into()), ..NewFile::default() };
    f.human().add(Input::Reader(&mut "二".as_bytes()), &new).unwrap();
    symlink("/", f.dir("store/乙方/接口/未归类/链接")).unwrap();
    let count = |s: Satchel| s.reindex().map(|r| (r.files, r.warnings.len())).unwrap();
    assert_eq!(count(f.agent()), (1, 0));
    assert_eq!(count(f.open(Caller::agent("Pi").unwrap(), Some(&f.dir("index"))).unwrap()), (0, 0));
    assert_eq!(count(f.human()), (2, 1));
    f.permissions.cross_project = true;
    assert_eq!(count(f.agent()), (2, 1));
    f.permissions.view = false;
    assert_eq!(code(f.agent().reindex()), "permission_denied");
    // 自动重建不受影响。
    f.drop_index();
    f.add("c.md", "三");
    f.permissions.view = true;
    assert_eq!(f.names(), ["a.md", "c.md"]);
}

#[test]
fn reserved_labels_are_refused() {
    for label in ["我", "外部", " 我 ", "我\u{200b}", "“外部”", "", "a\nb"] {
        assert!(Caller::agent(label).is_err(), "{label:?}");
    }
    for label in ["Claude", "我的脚本", "外部工具"] {
        Caller::agent(label).unwrap();
    }
}

// ---- 误导性的提示 ----

#[test]
fn hopeless_index_and_marker_get_useful_advice() {
    let f = Fixture::new();
    f.add("a.md", "一");
    let db = fs::read_dir(f.dir("index")).unwrap().flatten().map(|e| e.path()).find(|p| p.extension().unwrap() == "db");
    let db = db.unwrap();
    f.drop_index();
    fs::create_dir_all(db.join("占位")).unwrap();
    for message in
        [f.agent().list(&Filter::default()).unwrap_err().to_string(), f.agent().reindex().unwrap_err().to_string()]
    {
        assert!(message.contains(db.to_str().unwrap()) && !message.contains("satchel reindex"), "{message}");
    }
    f.drop_index();

    let marker = f.dir("store/.satchel.json");
    fs::write(&marker, "坏了").unwrap();
    let broken = f.open(Caller::human(), None).err().unwrap();
    assert_eq!(broken.code(), "bad_root");
    fs::remove_file(&marker).unwrap();
    for message in [broken.to_string(), f.open(Caller::human(), None).err().unwrap().to_string()] {
        assert!(message.contains("{\"format\": 1}"), "{message}");
    }
    // 照提示做就能恢复。
    fs::write(&marker, "{\"format\": 1}").unwrap();
    assert_eq!(f.names(), ["a.md"]);
}

#[test]
fn stored_file_as_a_source_gets_fitting_advice() {
    let f = Fixture::new();
    let path = f.add("a.md", "一").path;
    let write = f.agent().write(&target("a.md"), Input::Path(&path)).unwrap_err().to_string();
    assert!(write.contains("satchel revert") && !write.contains("再存一次"), "{write}");
    let add = f.agent().add(Input::Path(&path), &NewFile::default()).unwrap_err().to_string();
    assert!(add.contains("satchel mv"), "{add}");
}

// ---- 给界面用的只读接口 ----

#[test]
fn overview_shows_everything_and_keeps_alerts_until_dismissed() {
    let f = Fixture::new();
    f.add("a.md", "一");
    f.add("run.log", "日志");
    fs::create_dir_all(f.dir("store/乙方/接口/空任务")).unwrap();
    fs::remove_file(f.disk("日志临时/run.log")).unwrap();

    let human = f.human();
    let seen = human.overview().unwrap();
    assert_eq!(seen.projects.len(), 2);
    assert_eq!(seen.files.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["a.md"]);
    let tasks: Vec<String> = seen.tasks.iter().map(|(p, t)| format!("{p}/{t}")).collect();
    assert_eq!(tasks, ["乙方/接口/空任务", "甲方/报表/日报"]);
    assert_eq!(seen.alerts.len(), 1);
    assert!(seen.alerts[0].path.ends_with("run.log"));

    // 看过一遍不会消失；去掉时，期间新来的还在。
    f.add("late.log", "日志");
    fs::remove_file(f.disk("日志临时/late.log")).unwrap();
    assert_eq!(human.overview().unwrap().alerts.len(), 2);
    human.dismiss_alerts(&seen.alerts).unwrap();
    let left = human.overview().unwrap().alerts;
    assert_eq!(left.len(), 1);
    assert!(left[0].path.ends_with("late.log"));

    // 五个开关不影响人，但 agent 要能跨项目才能用。
    assert_eq!(code(f.agent().overview()), "permission_denied");
}

#[test]
fn alerts_told_to_an_agent_still_reach_the_user() {
    let f = Fixture::new();
    let lose = |name: &str| {
        f.add(name, "日志");
        fs::remove_file(f.disk(&format!("日志临时/{name}"))).unwrap();
        f.agent().list(&Filter::default()).unwrap();
    };
    lose("run.log");
    // 命令行只说一次，界面上还在。
    let agent = f.agent();
    assert_eq!(f.alerts(&agent).len(), 1);
    assert!(f.alerts(&agent).is_empty());
    let human = f.human();
    let seen = human.overview().unwrap().alerts;
    assert_eq!(seen.len(), 1);

    // 同样的事又发生一次，要再说一次，但不重复列出。
    lose("run.log");
    assert_eq!(f.alerts(&agent).len(), 1);
    assert_eq!(human.overview().unwrap().alerts, seen);
    human.dismiss_alerts(&seen).unwrap();
    assert!(human.overview().unwrap().alerts.is_empty());
    assert!(!f.dir("store/.alerts.json").exists());

    // 一直没人看时只留最近的。
    let many: Vec<_> = (0..250).map(|i| crate::layout::Alert::new("", i.to_string())).collect();
    crate::layout::Layout::open(&f.dir("store")).unwrap().add_alerts(&many).unwrap();
    assert_eq!(f.alerts(&human).len(), 250);
    let left = human.overview().unwrap().alerts;
    assert_eq!((left.len(), left[0].message.as_str()), (200, "50"));
}

/// 上限按全部提示文件合计，先去掉最早说的；没说过的一条也不能少。
#[test]
fn the_limit_on_told_alerts_covers_every_file() {
    let f = Fixture::new();
    let layout = crate::layout::Layout::open(&f.dir("store")).unwrap();
    let human = f.human();
    let add = |path: &str, from: usize, count: usize| {
        let new: Vec<_> = (from..from + count).map(|i| crate::layout::Alert::new(path, i.to_string())).collect();
        layout.add_alerts(&new).unwrap();
    };
    let messages = || -> Vec<usize> {
        let mut all: Vec<usize> = human.overview().unwrap().alerts.iter().map(|w| w.message.parse().unwrap()).collect();
        all.sort();
        all
    };
    // 第一份不能用的时候记在第二份里，恢复后又记在第一份里。
    let first = f.dir("store/.alerts.json");
    fs::create_dir(&first).unwrap();
    add("", 0, 150);
    // 除了这些，可能还有一条说第一份不能用。
    let count = |told: Vec<Warning>| told.iter().filter(|w| w.message.parse::<usize>().is_ok()).count();
    assert_eq!(count(human.take_alerts().unwrap()), 150);
    fs::remove_dir(&first).unwrap();
    add("", 1000, 150);
    // 看不到乙方的 agent 说的，不算乙方那几条说过。
    add("乙方/接口/联调/a.md", 5000, 230);
    assert_eq!(f.agent().take_alerts().unwrap().len(), 150);
    assert!(first.exists() && f.dir("store/.alerts-more.json").exists());
    let expected: Vec<usize> = (100..150).chain(1000..1150).chain(5000..5230).collect();
    assert_eq!(messages(), expected);
    assert_eq!(human.take_alerts().unwrap().len(), 230);
    assert_eq!(messages(), (5030..5230).collect::<Vec<_>>());
}

#[test]
fn listed_files_open_without_a_scan_but_not_outside_the_store() {
    let f = Fixture::new();
    let file = f.add("a.md", "一");
    let human = f.human();
    let read = |file: &FileInfo| human.open_listed(file).and_then(|mut o| o.bytes()).map(|(b, _)| b);
    assert_eq!(read(&file).unwrap(), "一".as_bytes());
    // 占着锁也能打开。
    let lock = fs::File::open(f.dir("store/.lock")).unwrap();
    lock.lock().unwrap();
    assert_eq!(read(&file).unwrap(), "一".as_bytes());
    drop(lock);

    fs::write(f.dir("secret.md"), "外面").unwrap();
    for path in ["secret.md", "store/甲方/报表/日报/../../../../secret.md", "store/甲方/报表/日报/.meta.json"]
    {
        assert_eq!(code(read(&FileInfo { path: f.dir(path), ..file.clone() })), "not_found", "{path}");
    }
    fs::rename(f.disk("工作文档"), f.dir("moved")).unwrap();
    assert_eq!(code(read(&file)), "io");
    symlink(f.dir("moved"), f.disk("工作文档")).unwrap();
    assert_ne!(code(read(&file)), "ok");
}

#[test]
fn filter_narrows_an_existing_list() {
    let f = Fixture::new();
    let file = f.add("日报说明.MD", "一");
    let all = Filter::default();
    assert!(all.accepts(&file));
    let project = |name: &str| Scope::Project(name.parse().unwrap());
    assert!(Filter { scope: project("甲方/报表"), ..all.clone() }.accepts(&file));
    assert!(!Filter { scope: project("甲方/别的"), ..all.clone() }.accepts(&file));
    assert!(Filter { usage: Some(Usage::Document), tags: vec!["报表".into()], ..all.clone() }.accepts(&file));
    assert!(!Filter { usage: Some(Usage::Input), ..all.clone() }.accepts(&file));
    assert!(!Filter { tags: vec!["报表".into(), "没有".into()], ..all.clone() }.accepts(&file));
    assert!(Filter { name: Some("说明.md".into()), ..all.clone() }.accepts(&file));
    assert!(Filter { since: Some(file.changed_at), ..all.clone() }.accepts(&file));
    assert!(!Filter { until: Some(file.changed_at), ..all }.accepts(&file));
}

#[test]
fn linked_files_stay_inside_the_project() {
    let f = Fixture::new();
    let file = f.add("a.md", "一");
    let root = f.human().root().to_owned();
    let put = |rel: &str| {
        let path = f.dir("store").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "图").unwrap();
        path
    };
    let near = put("甲方/报表/日报/工作文档/图.png");
    let beside = put("甲方/报表/日报/输入资料/图.png");
    let other_task = put("甲方/报表/周报/输入资料/图.png");
    let other_project = put("乙方/接口/联调/图.png");
    // 名字以本项目名开头的另一个项目。
    put("甲方/报表二/日报/图.png");
    put("甲方/报表/.内部/图.png");
    put("甲方/报表/日报/.内部/图.png");
    fs::write(f.dir("外面.png"), "图").unwrap();
    symlink(&other_project, f.disk("工作文档/链到别的项目.png")).unwrap();
    symlink(f.dir("外面.png"), f.disk("工作文档/链到外面.png")).unwrap();
    symlink(f.dir("store/乙方"), f.disk("工作文档/目录链接")).unwrap();
    symlink(f.dir("store/甲方/报表/.内部/图.png"), f.disk("工作文档/链到内部.png")).unwrap();
    symlink(&beside, f.disk("工作文档/链到同项目.png")).unwrap();

    let object = fs::read_dir(f.dir("store/.versions/objects")).unwrap().next().unwrap().unwrap().path();
    let object = fs::read_dir(object).unwrap().next().unwrap().unwrap().path();
    let object = format!("../../../../{}", object.strip_prefix(&root).unwrap().display());

    for link in [
        "../../../../乙方/接口/联调/图.png",
        "../../../报表二/日报/图.png",
        "../../../../../外面.png",
        "../../.内部/图.png",
        "../.内部/图.png",
        "../.meta.json",
        "../../.project.json",
        object.as_str(),
        "链到别的项目.png",
        "链到外面.png",
        "目录链接/接口/联调/图.png",
        "链到内部.png",
        near.to_str().unwrap(),
        "/etc/hostname",
        "没有.png",
        "..",
        "",
    ] {
        assert_eq!(file.linked(&root, link), None, "{link}");
    }
    for (link, real) in [
        ("图.png", &near),
        ("./图.png", &near),
        ("../输入资料/图.png", &beside),
        ("../../周报/输入资料/图.png", &other_task),
        // 绕出去又回到同一个项目，最后的位置没有问题。
        ("../../../报表/日报/输入资料/图.png", &beside),
        ("链到同项目.png", &beside),
    ] {
        assert_eq!(file.linked(&root, link).as_ref(), Some(real), "{link}");
    }
}

// ---- 永久删除 ----

impl Fixture {
    fn objects(&self) -> usize {
        let dirs = fs::read_dir(self.dir("store/.versions/objects")).unwrap();
        dirs.map(|d| fs::read_dir(d.unwrap().path()).unwrap().count()).sum()
    }

    fn history(&self, id: &str) -> PathBuf {
        self.dir("store/.versions/files").join(format!("{id}.json"))
    }

    /// 把第 1 到 `upto` 版改成 `days` 天前被替换的。
    fn age(&self, id: &str, upto: u64, days: i64) {
        let mut value: serde_json::Value = serde_json::from_slice(&fs::read(self.history(id)).unwrap()).unwrap();
        let then = jiff::Timestamp::now().checked_sub(jiff::SignedDuration::from_hours(days * 24)).unwrap();
        for version in value["versions"].as_array_mut().unwrap() {
            if version["n"].as_u64().unwrap() <= upto {
                version["replaced_at"] = then.to_string().into();
            }
        }
        fs::write(self.history(id), value.to_string()).unwrap();
    }

    fn numbers(&self, name: &str) -> Vec<u32> {
        self.versions(name).into_iter().map(|v| v.n).collect()
    }

    /// 存放目录里除锁和临时文件以外的全部内容。
    fn everything(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, out)
                } else {
                    out.push((path.clone(), fs::read(&path).unwrap_or_default()))
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.dir("store"), &mut out);
        out.sort();
        out
    }
}

/// `a.md` 有 15 个旧版本“一1”到“一15”，当前是“一16”；前 `aged` 个是 100 天前的。
fn with_versions(aged: u64) -> (Fixture, FileInfo) {
    let f = Fixture::new();
    let file = f.add("a.md", "一1");
    for i in 2..=16 {
        f.write("a.md", &format!("一{i}")).unwrap();
    }
    f.age(&file.id, aged, 100);
    (f, file)
}

#[test]
fn cleanup_follows_both_limits() {
    let (f, _) = with_versions(3);
    // 超过 10 个的有 5 个，其中只有 3 个满 90 天。
    let plan = f.human().plan_cleanup().unwrap();
    assert_eq!((plan.versions, plan.files, plan.freed), (3, 1, 3 * 4));
    assert_eq!(plan.used, 9 * 4 + 6 * 5);

    let (f, file) = with_versions(15);
    // 第 1 版的内容正是另一个文件现在的内容，第 2 版在回收站的文件里，第 3 版写在损坏后另存的记录里。
    f.add("b.md", "一1");
    f.add("c.md", "一2");
    let trashed = f.agent().delete(&target("c.md")).unwrap().trash_id;
    let hash = f.versions("a.md")[2].hash.clone();
    fs::write(f.history(&file.id).with_extension("json.bad-abc"), format!("坏了 \"{hash}\"")).unwrap();
    let before = f.everything();
    assert_eq!(code(f.agent().plan_cleanup()), "permission_denied");
    let plan = f.human().plan_cleanup().unwrap();
    assert_eq!((plan.versions, plan.freed), (5, 2 * 4), "只有第 4、5 版没有别处要用");
    assert_eq!(code(f.agent().clean_versions(&plan)), "permission_denied");
    assert!(f.everything() == before, "只看不删");

    let objects = f.objects();
    f.human().clean_versions(&plan).unwrap();
    assert_eq!(f.numbers("a.md"), (6..=15).collect::<Vec<_>>());
    assert_eq!(f.objects(), objects - 2);
    for n in 6..=15 {
        assert_eq!(f.content("a.md", Some(n)), format!("一{n}"));
    }
    assert_eq!((f.content("a.md", None), f.content("b.md", None)), ("一16".into(), "一1".into()));
    f.human().restore(&trashed, None).unwrap();
    assert_eq!(f.content("c.md", None), "一2");
    // 当前内容的备份还在：外部改坏了也找得回来。
    fs::write(f.disk("工作文档/a.md"), "外部改的").unwrap();
    assert_eq!(f.content("a.md", Some(16)), "一16");
    fs::remove_file(f.disk("工作文档/b.md")).unwrap();
    assert_eq!(f.human().trash(&Scope::All).unwrap().entries[0].name, "b.md");
    // 刚才又多了一版，满 90 天的第 6 版轮到了；再清一次就没有了。
    let plan = f.human().plan_cleanup().unwrap();
    assert_eq!(plan.versions, 1);
    f.human().clean_versions(&plan).unwrap();
    assert_eq!(f.human().plan_cleanup().unwrap().versions, 0);
}

#[test]
fn versions_of_trashed_files_are_not_cleaned() {
    let (f, _) = with_versions(15);
    let id = f.agent().delete(&target("a.md")).unwrap().trash_id;
    assert_eq!(f.human().plan_cleanup().unwrap().versions, 0);
    f.human().restore(&id, None).unwrap();
    assert_eq!(f.numbers("a.md").len(), 15);
    assert_eq!(f.human().plan_cleanup().unwrap().versions, 5);
}

#[test]
fn cleanup_does_only_what_was_confirmed() {
    let (f, _) = with_versions(15);
    let plan = f.human().plan_cleanup().unwrap();
    f.write("a.md", "又改了").unwrap();
    let before = f.everything();
    assert_eq!(code(f.human().clean_versions(&plan)), "busy");
    assert!(f.everything() == before);

    // 有一份记录读不了，就不知道它需要哪些内容。
    let plan = f.human().plan_cleanup().unwrap();
    let locked = f.dir("store/乙方/接口");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let refused = f.human().clean_versions(&plan).unwrap_err();
    let purge = f.human().purge_trash(&[]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(refused.code() == "corrupt" && refused.to_string().contains("什么都没有删"), "{refused}");
    assert!(purge.is_err());
    assert!(f.everything() == before);
}

#[test]
fn an_interrupted_cleanup_can_be_finished() {
    let (f, _) = with_versions(15);
    let id = f.agent().delete(&target("a.md")).map(|t| t.trash_id).unwrap();
    let interrupt = |act: &dyn Fn()| {
        hook::set(|step| {
            if step == "objects-removed" {
                panic!("被杀")
            }
        });
        assert!(catch_unwind(AssertUnwindSafe(act)).is_err());
        hook::clear();
    };
    f.human().restore(&id, None).unwrap();
    let plan = f.human().plan_cleanup().unwrap();
    interrupt(&|| f.human().clean_versions(&plan).unwrap());
    let plan = f.human().plan_cleanup().unwrap();
    assert_eq!((plan.versions, plan.freed), (5, 0), "还列着，再清一次即可");
    f.human().clean_versions(&plan).unwrap();
    assert_eq!((f.numbers("a.md").len(), f.objects()), (10, 11));

    let id = f.agent().delete(&target("a.md")).unwrap().trash_id;
    interrupt(&|| _ = f.human().purge_trash(std::slice::from_ref(&id)).unwrap());
    assert_eq!(f.human().trash(&Scope::All).unwrap().entries.len(), 1);
    f.human().purge_trash(&[id]).unwrap();
    assert_eq!(f.objects(), 0, "没有留下没人认得的内容");
}

#[test]
fn purging_removes_only_the_chosen_entries() {
    let (f, file) = with_versions(0);
    f.add("b.md", "一3");
    f.add("c.md", "丙");
    f.add("d.log", "日志");
    let trash = |name: &str| f.agent().delete(&target(name)).unwrap().trash_id;
    let (a, c, log) = (trash("a.md"), trash("c.md"), trash("d.log"));
    let broken = trash("b.md");
    let record = f.dir("store/.trash").join(&broken).join("entry.json");
    fs::write(&record, fs::read_to_string(&record).unwrap().replace("\"deleted_at\"", "\"x\"")).unwrap();

    let before = f.everything();
    assert_eq!(code(f.agent().purge_trash(std::slice::from_ref(&a))), "permission_denied");
    assert!(f.everything() == before);
    let overview = f.human().overview().unwrap();
    assert_eq!((overview.trash.len(), overview.unreadable_trash.len()), (3, 1));

    let done = f.human().purge_trash(&[a.clone(), log, broken.clone(), "zzzzzzzzzzzz".into()]).unwrap();
    // 16 份内容里的“一3”还要给读不出来的那个条目留着；另加回收站里的两个文件。
    assert_eq!((done.files, done.freed), (2, 8 * 4 + 7 * 5 + 5 + 6));
    assert!(!f.history(&file.id).exists() && !f.dir("store/.trash").join(&a).exists());
    assert!(record.with_file_name("file").join("b.md").exists(), "读不出来的不动");
    assert_eq!(f.objects(), 2);
    f.human().restore(&c, None).unwrap();
    assert_eq!(f.content("c.md", None), "丙");
}

#[test]
fn a_draft_can_be_kept_as_a_version() {
    let f = Fixture::new();
    let file = f.add("a.md", "一");
    f.write("a.md", "二").unwrap();
    let stash = |text: &str| f.human().stash(&target(&file.id), Input::Reader(&mut text.as_bytes()));
    assert_eq!(stash("我改的").unwrap(), Some(2));
    assert_eq!(stash("二").unwrap(), None);
    assert_eq!(f.content("a.md", None), "二");
    assert_eq!((f.content("a.md", Some(1)), f.content("a.md", Some(2))), ("一".into(), "我改的".into()));
    assert_eq!(f.versions("a.md")[1].written_by, "我");
    f.write("a.md", "三").unwrap();
    assert_eq!(f.content("a.md", Some(3)), "二");
    f.add("b.log", "日志");
    assert_eq!(code(f.human().stash(&target("b.log"), Input::Reader(&mut &b"x"[..]))), "invalid");
}

#[path = "tests_manage.rs"]
mod manage;

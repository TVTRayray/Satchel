//! 核心库测试：外部改动、中断恢复、索引重建和安全检查。全部在临时目录里进行。

use crate::{
    config::{Config, Permissions},
    *,
};
use std::{
    fs,
    os::unix::fs::symlink,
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
        let config = Config { path: self.dir("config.toml"), root: self.dir("store"), permissions: self.permissions };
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
    assert!(f.agent().trash(&Scope::Current).unwrap().is_empty());
}

#[test]
fn external_delete_is_recoverable() {
    let f = Fixture::new();
    let id = f.add("a.md", "一").id;
    f.add("run.log", "日志");
    fs::remove_dir_all(f.disk("")).unwrap();
    assert!(f.names().is_empty());
    let trash = f.agent().trash(&Scope::Current).unwrap();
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
    assert!(f.agent().trash(&Scope::Current).unwrap().is_empty());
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
    let trash = f.agent().trash(&Scope::Current).unwrap();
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
            agent.trash(&Scope::Current).unwrap(),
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

#[test]
fn newer_format_is_left_alone() {
    let f = Fixture::new();
    f.add("a.md", "一");
    let newer = r#"{ "format": 2, "files": [] }"#;
    fs::write(f.disk(".meta.json"), newer).unwrap();
    assert_eq!(code(f.agent().list(&Filter::default())), "bad_root");
    assert_eq!(fs::read_to_string(f.disk(".meta.json")).unwrap(), newer);
}

#[test]
fn hand_edited_meta_cannot_point_outside() {
    let f = Fixture::new();
    f.add("a.md", "一");
    let text = fs::read_to_string(f.disk(".meta.json")).unwrap();
    let id = f.agent().locate(&target("a.md")).unwrap().id;
    let bad = text.replace(&id, "../../../../x").replace("}\n  }\n}", "},\n\"../../../x\": 0 }\n}");
    fs::write(f.disk(".meta.json"), text.replace(&id, "../../../../x")).unwrap();
    f.write("a.md", "二").unwrap();
    assert_eq!(f.versions("a.md").len(), 1);
    fs::write(f.disk(".meta.json"), bad).unwrap();
    assert_eq!(f.names(), ["a.md"]);
}

// ---- 中断 ----

#[test]
fn interrupted_move_keeps_the_same_file() {
    let f = Fixture::new();
    let id = f.add("a.md", "一").id;
    let old_meta = fs::read(f.disk(".meta.json")).unwrap();
    let to = Destination { task: Some("周报".into()), ..Destination::default() };
    f.agent().relocate(&target("a.md"), &to).unwrap();
    // 新位置写完，旧位置的 .meta.json 还没更新。
    fs::write(f.disk(".meta.json"), old_meta).unwrap();
    f.drop_index();
    assert_eq!(f.agent().locate(&target("a.md")).unwrap().id, id);
    assert!(f.agent().trash(&Scope::Current).unwrap().is_empty());
}

#[test]
fn interrupted_delete_and_restore_settle() {
    let f = Fixture::new();
    let id = f.add("a.md", "一").id;
    let meta = fs::read(f.disk(".meta.json")).unwrap();
    let trashed = f.agent().delete(&target("a.md")).unwrap();
    // 文件已进回收站，.meta.json 还没更新。
    fs::write(f.disk(".meta.json"), &meta).unwrap();
    f.drop_index();
    assert!(f.names().is_empty());
    assert_eq!(f.agent().trash(&Scope::Current).unwrap().len(), 1);

    // 恢复时文件已移回，记录还没写。
    let dir = f.dir("store/.trash").join(&trashed.trash_id);
    fs::rename(dir.join("file/a.md"), f.disk("工作文档/a.md")).unwrap();
    let info = f.agent().locate(&target("a.md")).unwrap();
    assert_eq!((info.id, info.tags), (id, vec!["报表".to_owned()]));
    assert!(!dir.exists());
    assert!(f.agent().trash(&Scope::Current).unwrap().is_empty());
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
    let trash = f.agent().trash(&Scope::Current).unwrap();
    assert_eq!(code(f.agent().restore(&trash[0].trash_id, None)), "already_exists");
    assert_eq!(fs::read_to_string(outside.join("工作文档/秘密.md")).unwrap(), "秘密");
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

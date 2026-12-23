//! 用编译出的 `satchel` 做端到端测试。每个测试都有自己的临时 HOME、XDG 目录和虚构仓库。

use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::TempDir;

struct Env {
    tmp: TempDir,
}

impl Env {
    /// 仓库 `code` 登记为 `甲方/报表`，另有 worktree `wt/报表-修复`；`other` 登记为 `乙方/接口`。
    fn new() -> Env {
        let env = Env { tmp: tempfile::tempdir().unwrap() };
        for dir in ["home", "config/satchel", "data", "store", "code/src/deep", "other", "wt"] {
            fs::create_dir_all(env.dir(dir)).unwrap();
        }
        env.permissions("");
        for repo in ["code", "other"] {
            env.git(repo, &["init", "-q", "-b", "main"]);
            fs::write(env.dir(repo).join("README.md"), "虚构仓库\n").unwrap();
            fs::write(env.dir(repo).join(".gitignore"), "/target\n").unwrap();
            env.git(repo, &["add", "."]);
            env.git(repo, &["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "init"]);
        }
        env.git("code", &["worktree", "add", "-q", "../wt/报表-修复"]);
        env.ok("code", &["project", "register", "--client", "甲方", "--name", "报表"]);
        env.ok("other", &["project", "register", "--client", "乙方", "--name", "接口"]);
        env
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.tmp.path().canonicalize().unwrap().join(name)
    }

    fn permissions(&self, lines: &str) {
        let text = format!("root = {:?}\n[permissions]\n{lines}\n", self.dir("store"));
        fs::write(self.dir("config/satchel/config.toml"), text).unwrap();
    }

    fn command(&self, cwd: &str, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_satchel"));
        command
            .args(args)
            .current_dir(self.dir(cwd))
            .env("HOME", self.dir("home"))
            .env("XDG_CONFIG_HOME", self.dir("config"))
            .env("XDG_DATA_HOME", self.dir("data"))
            .stdin(Stdio::null());
        command
    }

    fn run(&self, cwd: &str, args: &[&str]) -> Output {
        self.command(cwd, args).output().unwrap()
    }

    fn ok(&self, cwd: &str, args: &[&str]) -> String {
        let out = self.run(cwd, args);
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, cwd: &str, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(cwd, &[args, &["--json"]].concat())).unwrap()
    }

    /// 返回退出码和错误文字，并确认标准输出为空。
    fn fail(&self, cwd: &str, args: &[&str]) -> (i32, String) {
        let out = self.run(cwd, args);
        assert!(!out.status.success(), "{args:?} 本应失败");
        assert!(out.stdout.is_empty(), "{args:?} 失败时不应有输出");
        (out.status.code().unwrap(), String::from_utf8(out.stderr).unwrap())
    }

    fn pipe(&self, cwd: &str, args: &[&str], input: &[u8]) -> Output {
        let mut child = self
            .command(cwd, args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // 被拒绝的命令不读标准输入，这里写失败是正常的。
        let _ = child.stdin.take().unwrap().write_all(input);
        child.wait_with_output().unwrap()
    }

    fn put(&self, cwd: &str, name: &str, content: &[u8]) {
        let out = self.pipe(cwd, &["add", "-", "--name", name, "--task", "日报"], content);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    fn git(&self, cwd: &str, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(self.dir(cwd))
            .env("HOME", self.dir("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    /// 一个目录下所有文件的路径和内容（`skip` 开头的除外），用来确认什么都没变。
    fn snapshot(&self, dir: &str, skip: &[&str]) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in fs::read_dir(dir).unwrap().flatten() {
                match entry.file_type().unwrap().is_dir() {
                    true => walk(&entry.path(), out),
                    false => out.push((entry.path(), fs::read(entry.path()).unwrap())),
                }
            }
        }
        let root = self.dir(dir);
        let mut out = Vec::new();
        walk(&root, &mut out);
        out.retain(|(p, _)| !skip.iter().any(|s| p.strip_prefix(&root).unwrap().starts_with(s)));
        out.sort();
        out
    }
}

fn names(value: &Value, key: &str) -> Vec<String> {
    let mut names: Vec<String> =
        value[key].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap().to_owned()).collect();
    names.sort();
    names
}

// ---- 需求第 10 节 ----

/// 第 1 条
#[test]
fn stores_from_repo_and_worktree_without_touching_git() {
    let env = Env::new();
    for dir in ["code", "wt/报表-修复"] {
        fs::write(env.dir(dir).join("口径说明.md"), "草稿\n").unwrap();
        fs::create_dir_all(env.dir(dir).join("target")).unwrap();
        fs::write(env.dir(dir).join("target/x.o"), "x").unwrap();
    }
    let status = |dir| env.git(dir, &["status", "--porcelain", "--ignored"]);
    let before = (status("code"), status("wt/报表-修复"));
    let index = fs::read(env.dir("code/.git/index")).unwrap();
    let tree = env.snapshot("code", &[]);

    env.ok("code/src/deep", &["add", "../../口径说明.md", "--task", "日报"]);
    env.ok("wt/报表-修复", &["add", "口径说明.md", "--task", "修复"]);
    for task in ["日报", "修复"] {
        let stored = env.dir("store/甲方/报表").join(task).join("工作文档/口径说明.md");
        assert_eq!(fs::read_to_string(stored).unwrap(), "草稿\n");
    }
    // 其余命令同样不碰仓库。
    env.ok("code", &["search", "草稿"]);
    env.ok("code", &["rm", "日报/工作文档/口径说明.md"]);
    env.ok("code", &["reindex"]);
    assert!(fs::read(env.dir("code/.git/index")).unwrap() == index);
    assert!(env.snapshot("code", &[]) == tree);
    assert_eq!((status("code"), status("wt/报表-修复")), before);
}

/// 第 3 条：外部软件改完后能恢复上一版
#[test]
fn external_edit_can_be_reverted() {
    let env = Env::new();
    env.put("code", "a.md", "第一版\n".as_bytes());
    let path = env.ok("code", &["path", "a.md"]);
    fs::write(path.trim(), "外部改动\n").unwrap();
    assert_eq!(env.ok("code", &["read", "a.md"]), "外部改动\n");
    let versions = env.json("code", &["versions", "a.md"]);
    assert_eq!(versions["versions"].as_array().unwrap().len(), 1);
    assert_eq!(env.ok("code", &["read", "a.md", "--version", "1"]), "第一版\n");
    env.ok("code", &["revert", "a.md", "--to", "1"]);
    assert_eq!(fs::read_to_string(path.trim()).unwrap(), "第一版\n");
    assert_eq!(env.ok("code", &["read", "a.md", "--version", "2"]), "外部改动\n");
}

/// 第 4 条
#[test]
fn deleted_file_is_restored_in_place() {
    let env = Env::new();
    let content = [0u8, 159, 146, 150, 13, 10, 255];
    env.put("code", "数据.bin", &content);
    let path = env.ok("code", &["path", "数据.bin"]);
    let id = env.json("code", &["rm", "数据.bin"])["deleted"][0]["trash_id"].as_str().unwrap().to_owned();
    assert!(!Path::new(path.trim()).exists());
    assert_eq!(names(&env.json("code", &["trash"]), "trash"), ["数据.bin"]);
    env.ok("code", &["restore", &id]);
    assert_eq!(fs::read(path.trim()).unwrap(), content);
    assert!(names(&env.json("code", &["trash"]), "trash").is_empty());
}

/// 第 5 条
#[test]
fn deleting_the_index_loses_nothing() {
    let env = Env::new();
    env.put("code", "a.md", b"one");
    env.pipe("code", &["write", "a.md"], b"two");
    env.ok("code", &["tag", "a.md", "--add", "报表,待执行"]);
    env.put("code", "b.md", b"gone");
    env.ok("code", &["rm", "b.md"]);
    let state = || {
        [&["list"][..], &["versions", "a.md"], &["trash"], &["project", "list"], &["search", "two"]]
            .map(|args| env.json("code", args))
    };
    let before = state();
    assert_eq!(before[0]["files"][0]["tags"], serde_json::json!(["报表", "待执行"]));
    fs::remove_dir_all(env.dir("data/satchel")).unwrap();
    assert_eq!(state(), before);
    env.ok("code", &["reindex"]);
    assert_eq!(state(), before);
}

/// 第 6 条里核心库负责的部分：复制到别处并改配置后仍可用
#[test]
fn copied_store_works_after_changing_the_root() {
    let env = Env::new();
    env.put("code", "a.md", b"one");
    env.pipe("code", &["write", "a.md"], b"two");
    let moved = env.dir("moved");
    assert!(Command::new("cp").arg("-r").arg(env.dir("store")).arg(&moved).status().unwrap().success());
    fs::remove_dir_all(env.dir("store")).unwrap();
    fs::write(env.dir("config/satchel/config.toml"), format!("root = {moved:?}\n")).unwrap();
    assert_eq!(env.ok("code", &["read", "a.md", "--version", "1"]), "one");
    assert!(env.ok("code", &["path", "a.md"]).starts_with(moved.to_str().unwrap()));
}

/// 第 8 条
#[test]
fn each_switch_blocks_its_commands_and_changes_nothing() {
    let env = Env::new();
    env.put("code", "a.md", b"one");
    env.pipe("code", &["write", "a.md"], b"two");
    env.put("code", "old.md", b"old");
    env.put("other", "theirs.md", b"theirs");
    let trash_id = env.json("code", &["rm", "old.md"])["deleted"][0]["trash_id"].as_str().unwrap().to_owned();
    let a = env.json("code", &["path", "a.md"]);
    let (id, path) = (a["id"].as_str().unwrap(), a["path"].as_str().unwrap());
    let theirs = env.json("other", &["path", "theirs.md"]);
    let (their_id, their_path) = (theirs["id"].as_str().unwrap(), theirs["path"].as_str().unwrap());
    let source = env.dir("home/new.md");
    fs::write(&source, "new").unwrap();
    let source = source.to_str().unwrap();

    let cases: [(&str, &str, Vec<Vec<&str>>); 5] = [
        ("add", "新增", vec![vec!["add", source], vec!["add", "-", "--name", "x.md"]]),
        (
            "view",
            "查看",
            vec![
                vec!["list"],
                vec!["search", "one"],
                vec!["read", "a.md"],
                vec!["read", id, "--raw"],
                vec!["read", "a.md", "--version", "1"],
                vec!["path", "a.md"],
                vec!["path", path],
                vec!["versions", "a.md"],
                vec!["trash"],
                vec!["reindex"],
            ],
        ),
        (
            "edit",
            "修改",
            vec![
                vec!["write", "a.md", "--from", source],
                vec!["mv", "a.md", "--name", "b.md"],
                vec!["mv", id, "--task", "周报"],
                vec!["tag", "a.md", "--add", "x"],
                vec!["revert", "a.md", "--to", "1"],
            ],
        ),
        ("delete", "删除", vec![vec!["rm", "a.md"], vec!["rm", path], vec!["restore", &trash_id]]),
        (
            "cross_project",
            "跨项目访问",
            vec![
                vec!["list", "--all"],
                vec!["list", "--project", "乙方/接口"],
                vec!["search", "theirs", "--all"],
                vec!["search", "theirs", "--project", "乙方/接口"],
                vec!["read", "theirs.md", "--project", "乙方/接口"],
                vec!["path", their_path],
                vec!["path", "乙方/接口/日报/工作文档/theirs.md"],
                vec!["trash", "--all"],
                vec!["trash", "--project", "乙方/接口"],
            ],
        ),
    ];
    // 只比较文件、版本和回收站；.meta.json 也在内。
    let before = env.snapshot("store", &[".tmp"]);
    for (key, label, commands) in &cases {
        env.permissions(&format!("{key} = false"));
        for args in commands {
            let (code, message) = env.fail("code", args);
            assert_eq!(code, 3, "{args:?}: {message}");
            assert!(message.contains(label), "{args:?}: {message}");
            assert!(!message.contains("theirs"), "提示里不能带出其他项目的文件名：{message}");
        }
        assert!(env.snapshot("store", &[".tmp"]) == before, "{key} 关闭时有文件变了");
    }
    // 只写编号时看不出是别的项目的文件，答复与不存在的编号一样。
    env.permissions("");
    let (code, message) = env.fail("code", &["read", their_id]);
    let (missing_code, missing) = env.fail("code", &["read", "aaaaaaaaaaaa"]);
    assert_eq!((code, message.replace(their_id, "")), (missing_code, missing.replace("aaaaaaaaaaaa", "")));
    // “查看”关闭时，单开“跨项目访问”也什么都看不到。
    env.permissions("view = false\ncross_project = true");
    for args in [&["list", "--all"][..], &["search", "theirs", "--all"], &["trash", "--all"], &["read", their_id]] {
        let (code, message) = env.fail("code", args);
        assert!(code == 3 && message.contains("查看"), "{args:?}: {message}");
    }
    assert!(env.snapshot("store", &[".tmp"]) == before);
    // 重新打开后全部可用；会改动的命令放在最后。
    env.permissions("cross_project = true");
    for args in cases.iter().filter(|c| c.0 == "view" || c.0 == "cross_project").flat_map(|c| &c.2) {
        env.ok("code", args);
    }
    env.ok("code", &["add", source]);
    env.ok("code", &["write", "a.md", "--from", source]);
    env.ok("code", &["tag", "a.md", "--add", "x"]);
    env.ok("code", &["revert", "a.md", "--to", "1"]);
    env.ok("code", &["mv", "a.md", "--name", "b.md"]);
    env.ok("code", &["rm", "b.md"]);
    env.ok("code", &["restore", &trash_id]);
}

#[test]
fn other_projects_stay_read_only_with_every_switch_on() {
    let env = Env::new();
    env.put("other", "theirs.md", b"theirs");
    env.permissions("cross_project = true");
    let source = env.dir("other/README.md");
    let before = env.snapshot("store", &[".tmp"]);
    for args in [
        vec!["add", source.to_str().unwrap(), "--project", "乙方/接口"],
        vec!["write", "theirs.md", "--project", "乙方/接口", "--from", source.to_str().unwrap()],
        vec!["mv", "theirs.md", "--project", "乙方/接口", "--name", "x.md"],
        vec!["tag", "theirs.md", "--project", "乙方/接口", "--add", "x"],
        vec!["rm", "theirs.md", "--project", "乙方/接口"],
    ] {
        let (code, message) = env.fail("code", &args);
        assert_eq!(code, 3, "{message}");
        assert!(message.contains("不能写入其他项目"), "{message}");
    }
    assert!(env.snapshot("store", &[".tmp"]) == before);
}

#[test]
fn hidden_files_are_not_named_in_messages() {
    let env = Env::new();
    env.put("code", "same.md", b"1");
    let out = env.pipe("code", &["add", "-", "--name", "same.md", "--task", "机密任务"], b"2");
    assert!(out.status.success());
    env.permissions("view = false");
    let (_, message) = env.fail("code", &["rm", "same.md"]);
    assert!(!message.contains("机密任务"), "{message}");
    assert!(!env.ok("code", &["status"]).contains("机密任务"));
}

// ---- 当前客户的“公共” ----

const SHARED: &str = "甲方/公共";

#[test]
fn shared_files_can_be_added_but_not_changed() {
    let env = Env::new();
    // 只受“新增”控制：其余四个开关全关也能存；第一次存入时自动建立。
    env.permissions("view = false\nedit = false\ndelete = false\ncross_project = false");
    assert!(!env.ok("code", &["project", "list"]).contains("公共"));
    let args = ["add", "-", "--shared", "--name", "约定.md", "--task", "接口", "--use", "交付物", "--tag", "共用,接口"];
    let out = env.pipe("code", &args, "第一份".as_bytes());
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8(out.stdout).unwrap().contains("甲方/公共/接口/交付物/约定.md"));
    assert!(env.ok("code", &["project", "list"]).contains(SHARED));
    // 写明项目名是一样的，worktree 里也可以。
    let out = env.pipe("wt/报表-修复", &["add", "-", "--project", SHARED, "--name", "b.md"], b"b");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    // 开关全开也不能改。文件存不存在，答复都一样。
    env.permissions("cross_project = true");
    let listed = env.json("code", &["list", "--project", SHARED]);
    assert_eq!(names(&listed, "files"), ["b.md", "约定.md"]);
    let file = listed["files"].as_array().unwrap().iter().find(|f| f["name"] == "约定.md").unwrap();
    assert_eq!(file["tags"], serde_json::json!(["共用", "接口"]));
    let id = file["id"].as_str().unwrap();
    let path = file["path"].as_str().unwrap();
    env.put("code", "mine.md", b"mine");
    let before = env.snapshot("store", &[".tmp"]);
    let mut denied = 0;
    for target in [vec!["约定.md", "--project", SHARED], vec!["没有.md", "--project", SHARED], vec![id], vec![path]]
    {
        for (command, rest) in [
            ("write", vec!["--from", "README.md"]),
            ("mv", vec!["--name", "x.md"]),
            ("mv", vec!["--task", "别处"]),
            ("tag", vec!["--add", "x"]),
            ("rm", vec![]),
            ("revert", vec!["--to", "1"]),
        ] {
            let (code, message) = env.fail("code", &[&[command], &target[..], &rest].concat());
            assert_eq!(code, 3, "{command} {target:?}: {message}");
            assert!(message.contains("只能新增文件"), "{message}");
            denied += 1;
        }
    }
    assert_eq!(denied, 24);
    // 当前项目的文件也移不进“公共”：移动命令没有换项目的写法，任务名也夹带不进去。
    assert_eq!(env.fail("code", &["mv", "mine.md", "--project", SHARED, "--task", "x"]).0, 3);
    assert_eq!(env.fail("code", &["mv", "mine.md", "--task", "../公共/接口"]).0, 1);
    assert!(env.snapshot("store", &[".tmp"]) == before);

    // 人删进回收站的，agent 看得到也不能恢复。
    fs::remove_file(path).unwrap();
    let trash = env.json("code", &["trash", "--project", SHARED]);
    let trash_id = trash["trash"][0]["trash_id"].as_str().unwrap();
    let before = env.snapshot("store", &[".tmp"]);
    assert_eq!(env.fail("code", &["restore", trash_id]).0, 3);
    assert_eq!(env.fail("code", &["restore", trash_id, "--name", "x.md"]).0, 3);
    assert!(env.snapshot("store", &[".tmp"]) == before);
}

#[test]
fn shared_additions_are_refused_when_they_should_be() {
    let env = Env::new();
    env.ok("home", &["project", "register", "--client", "乙方", "--name", "公共", "--no-repo"]);
    env.put("code", "mine.md", b"mine");
    let source = env.dir("code/README.md");
    let source = source.to_str().unwrap();
    let before = env.snapshot("store", &[".tmp"]);
    let refused = |cwd: &str, args: &[&str], code: i32, text: &str| {
        let (got, message) = env.fail(cwd, &[&["add", source], args].concat());
        assert_eq!(got, code, "{args:?}: {message}");
        assert!(message.contains(text), "{args:?}: {message}");
        assert!(env.snapshot("store", &[".tmp"]) == before, "{args:?}");
    };
    // “新增”关着；被拒绝时也不顺手建出“公共”。
    env.permissions("add = false\ncross_project = true");
    refused("code", &["--shared"], 3, "“新增”权限已关闭");
    // 其他客户的“公共”，已有的和没有的。
    env.permissions("cross_project = true");
    refused("code", &["--project", "乙方/公共"], 3, "不能写入其他项目");
    refused("code", &["--project", "丙方/公共"], 3, "不能写入其他项目");
    // 不在任何已登记的项目里。
    refused("home", &["--shared"], 6, "不属于任何已登记的项目");
    refused("home", &["--project", SHARED], 3, "不能写入其他项目");
    refused("home", &["--project", "乙方/公共"], 3, "不能写入其他项目");
    // 两种写法只能用一种。
    refused("code", &["--shared", "--project", SHARED], 2, "--project");
}

#[test]
fn a_taken_shared_name_is_refused_without_telling_more() {
    let env = Env::new();
    let add = |name: &str, content: &str| {
        env.pipe("code", &["add", "-", "--shared", "--name", name, "--task", "接口"], content.as_bytes())
    };
    assert!(add("a.md", "原来的").status.success());
    assert!(add("机密清单.md", "机密内容").status.success());
    let before = env.snapshot("store", &[".tmp"]);
    let out = add("a.md", "后来的");
    let message = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(4));
    assert!(message.contains("这个名字已被占用") && !message.contains("satchel write"), "{message}");
    assert!(!message.contains("机密"), "{message}");
    assert!(env.snapshot("store", &[".tmp"]) == before);

    // 看的命令仍要同时打开“查看”和“跨项目访问”。
    let path = env.dir("store/甲方/公共/接口/工作文档/机密清单.md");
    let look: [&[&str]; 6] = [
        &["list", "--project", SHARED],
        &["search", "机密", "--project", SHARED],
        &["read", "机密清单.md", "--project", SHARED],
        &["path", path.to_str().unwrap()],
        &["versions", "机密清单.md", "--project", SHARED],
        &["trash", "--project", SHARED],
    ];
    for switches in ["", "view = false\ncross_project = true"] {
        env.permissions(switches);
        for args in look {
            assert_eq!(env.fail("code", args).0, 3, "{switches:?} {args:?}");
        }
    }
    env.permissions("cross_project = true");
    for args in look {
        env.ok("code", args);
    }
}

#[test]
fn adding_shared_files_does_not_reveal_what_happened_there() {
    let env = Env::new();
    let add = |name: &str| {
        let out = env.pipe("code", &["add", "-", "--shared", "--name", name, "--task", "接口"], b"x");
        assert!(out.status.success());
        String::from_utf8([out.stdout, out.stderr].concat()).unwrap()
    };
    add("机密.md");
    add("机密.log");
    let dir = env.dir("store/甲方/公共/接口");
    for switches in ["", "view = false", "view = false\ncross_project = true"] {
        env.permissions(switches);
        // 外部删除、记录损坏、新放进来的文件和收不进来的链接，都是别人的事。
        let _ = fs::remove_file(dir.join("工作文档/机密.md"));
        let _ = fs::remove_file(dir.join("日志临时/机密.log"));
        fs::write(dir.join(".meta.json"), "坏了").unwrap();
        fs::write(dir.join("机密新增.md"), "y").unwrap();
        let _ = std::os::unix::fs::symlink("/nonexistent", dir.join("机密链接"));
        let said = add(&format!("n{}.md", switches.len()));
        assert!(!said.contains("机密") && !said.contains("提示"), "{switches:?}: {said}");
        assert!(!env.ok("code", &["status"]).contains("机密"), "{switches:?}");
    }
    // 提示没有丢，留给有权看到的人。
    env.permissions("cross_project = true");
    let out = env.run("code", &["list", "--all"]);
    assert!(String::from_utf8(out.stderr).unwrap().contains("机密.md 已被外部删除"));
}

#[test]
fn shared_project_is_created_once_and_survives_reindexing() {
    let env = Env::new();
    std::thread::scope(|scope| {
        for i in 0..10 {
            let env = &env;
            scope.spawn(move || {
                let args = ["add", "-", "--shared", "--name", &format!("f{i}.md"), "--tag", "共用"];
                let out = env.pipe("code", &args, b"x");
                assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            });
        }
    });
    env.permissions("cross_project = true");
    let look = || (env.ok("code", &["project", "list", "--json"]), env.ok("code", &["list", "--all", "--json"]));
    let before = look();
    assert_eq!(before.0.matches("公共").count(), 1);
    fs::remove_dir_all(env.dir("data/satchel")).unwrap();
    assert!(look() == before);
    assert_eq!(names(&env.json("code", &["list", "--project", SHARED]), "files").len(), 10);
}

// ---- 搜索与读取 ----

#[test]
fn chinese_search_in_utf8_and_gbk() {
    let env = Env::new();
    env.put("code", "说明.md", "取累计值的差，\n换秤当天取人工录入值\n".as_bytes());
    env.put("code", "导出.csv", &encoding_rs::GBK.encode("日期,焦炉,换秤\n2026-12-17,一号焦炉,是\n").0);
    env.put("code", "图.png", b"\x89PNG\r\n\x1a\n\0\0");
    env.put("code", "无关.md", "换了一个，秤\n100% 完成 a_b\n".as_bytes());
    let search = |args: &[&str]| names(&env.json("code", &[&["search"], args].concat()), "hits");
    assert_eq!(search(&["换秤"]), ["导出.csv", "说明.md"]);
    assert_eq!(search(&["秤"]), ["导出.csv", "无关.md", "说明.md"]);
    assert_eq!(search(&["一号焦炉"]), ["导出.csv"]);
    assert_eq!(search(&["换秤", "人工录入"]), ["说明.md"]);
    // 词可以分别出现在文件名和内容里。
    assert_eq!(search(&["说明", "换秤"]), ["说明.md"]);
    assert_eq!(search(&["PNG"]), ["图.png"]);
    // 通配符和引号按字面匹配。
    assert_eq!(search(&["0%"]), ["无关.md"]);
    assert_eq!(search(&["_b"]), ["无关.md"]);
    assert!(search(&["%焦"]).is_empty());
    assert!(search(&["\"换秤\" OR"]).is_empty());
    // 三个字以上走全文索引，它有自己的查询语法，同样要按字面。
    env.put("code", "符号.md", "比例(100%)_值 \"引用\" a*b* it's c:\\d {x: 1} -- NOT OR\n".as_bytes());
    for term in ["(100%)_", "\"引用\"", "a*b*", "it's", "c:\\d", "{x: 1}", "} -- NOT OR", "*b* it"] {
        assert_eq!(search(&[term]), ["符号.md"], "{term}");
    }
    for term in
        ["100%值", "a*b*c", "引用*", "比例 OR 换秤", "NOT 换秤", "text:比例", "^比例", "比例 + 值", "NEAR(比例 值)"]
    {
        assert!(search(&[term]).is_empty(), "{term}");
    }
    let hits = env.json("code", &["search", "换秤", "--use", "工作文档"]);
    assert_eq!(hits["hits"][0]["lines"][0], serde_json::json!({ "line": 2, "text": "换秤当天取人工录入值" }));

    assert!(env.ok("code", &["read", "导出.csv"]).contains("一号焦炉"));
    assert_eq!(env.json("code", &["read", "导出.csv"])["encoding"], "GBK");
    assert_eq!(env.fail("code", &["read", "图.png"]).0, 1);

    // 改过之后，旧内容搜不到、新内容搜得到。
    env.pipe("code", &["write", "说明.md"], "改成别的".as_bytes());
    assert_eq!(search(&["换秤"]), ["导出.csv"]);
    assert_eq!(search(&["别的"]), ["说明.md"]);
}

#[test]
fn large_text_is_indexed_up_to_the_limit_and_says_so() {
    let env = Env::new();
    let mut text = "开头标记\n".to_owned();
    text.push_str(&"0123456789abcdef 填充\n".repeat(230_000));
    text.push_str("结尾标记\n");
    env.put("code", "大.log", text.as_bytes());
    assert_eq!(names(&env.json("code", &["search", "开头标记"]), "hits"), ["大.log"]);
    let end = env.json("code", &["search", "结尾标记"]);
    assert!(names(&end, "hits").is_empty());
    assert_eq!(end["partially_indexed"].as_array().unwrap().len(), 1);
    assert_eq!(env.fail("code", &["read", "大.log"]).0, 1);
    assert_eq!(env.ok("code", &["read", "大.log", "--raw"]), text);
}

#[test]
fn list_filters() {
    let env = Env::new();
    env.put("code", "a.md", b"1");
    env.put("code", "b.sql", b"2");
    env.ok("code", &["tag", "b.sql", "--add", "待执行"]);
    let list = |args: &[&str]| names(&env.json("code", &[&["list"], args].concat()), "files");
    assert_eq!(list(&[]), ["a.md", "b.sql"]);
    assert_eq!(list(&["--use", "交付物"]), ["b.sql"]);
    assert_eq!(list(&["--tag", "待执行"]), ["b.sql"]);
    assert_eq!(list(&["--name", "A."]), ["a.md"]);
    assert!(list(&["--task", "别的"]).is_empty());
    assert_eq!(list(&["--since", "2020-01-01"]).len(), 2);
    assert!(list(&["--until", "2020-01-01"]).is_empty());
    assert_eq!(env.fail("code", &["list", "--since", "昨天"]).0, 1);
    assert_eq!(env.fail("code", &["list", "--use", "别的"]).0, 2);
}

// ---- 新增与登记 ----

#[test]
fn moving_a_source_never_touches_a_repo() {
    let env = Env::new();
    let (inside, outside) = (env.dir("code/草稿.md"), env.dir("home/下载.md"));
    fs::write(&inside, "一").unwrap();
    fs::write(&outside, "二").unwrap();
    env.fail("code", &["add", "草稿.md", "--move"]);
    assert!(inside.exists());
    env.ok("code", &["add", outside.to_str().unwrap(), "--move"]);
    assert!(!outside.exists());
    assert_eq!(env.ok("code", &["read", "下载.md"]), "二");
    // 存放路径里的文件不能再“存入”，否则能绕开查看和删除权限。
    let stored = env.ok("code", &["path", "下载.md"]);
    env.fail("code", &["add", stored.trim(), "--move", "--name", "x.md"]);
    assert!(Path::new(stored.trim()).exists());
}

#[test]
fn partial_batches_report_what_was_done() {
    let env = Env::new();
    fs::write(env.dir("home/a.md"), "a").unwrap();
    let out = env.run("home", &["status"]);
    assert!(out.status.success());
    let a = env.dir("home/a.md");
    let out = env.run("code", &["add", a.to_str().unwrap(), "没有.md", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let error: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(error["error"]["code"], "io");
    assert_eq!(names(&error["completed"], "added"), ["a.md"]);
}

#[test]
fn project_registration() {
    let env = Env::new();
    // 没登记的目录。
    let (code, message) = env.fail("home", &["list"]);
    assert_eq!(code, 6);
    assert!(message.contains("satchel project register"), "{message}");
    // 从 worktree 重复登记是同一个仓库；登记给别的项目则拒绝。
    let args = ["project", "register", "--client", "甲方", "--name", "报表"];
    assert_eq!(env.json("wt/报表-修复", &args)["repos"].as_array().unwrap().len(), 1);
    assert_eq!(env.fail("wt/报表-修复", &["project", "register", "--name", "抢占"]).0, 4);
    // 一个新项目对应多个仓库，一次写全；普通目录也可以，子目录也能认出。
    fs::create_dir_all(env.dir("plain/sub")).unwrap();
    fs::create_dir_all(env.dir("plain2")).unwrap();
    let (plain, plain2) = (env.dir("plain"), env.dir("plain2"));
    let two = ["--name", "两处", "--repo", plain.to_str().unwrap(), "--repo", plain2.to_str().unwrap()];
    env.ok("home", &[&["project", "register"], &two[..]].concat());
    env.ok("plain/sub", &["list"]);
    assert_eq!(env.json("plain2", &["status"])["project"]["repos"].as_array().unwrap().len(), 2);
    // 没有代码目录的“公共”。
    env.ok("home", &["project", "register", "--client", "甲方", "--name", "公共", "--no-repo"]);
    assert_eq!(env.json("home", &["project", "list"])["projects"].as_array().unwrap().len(), 4);
    // 登记不受开关控制。
    env.permissions("add = false\nview = false\nedit = false\ndelete = false");
    env.ok("home", &["project", "list"]);
    env.ok("home", &["project", "register", "--name", "新项目", "--no-repo"]);
}

/// 能追加代码目录的话，随便一个目录都能变成别的项目，绕过“跨项目访问”。
#[test]
fn registration_cannot_extend_a_project() {
    let env = Env::new();
    for dir in ["evil", "bare", "home2"] {
        fs::create_dir(env.dir(dir)).unwrap();
    }
    env.put("other", "机密.md", "乙方的内容".as_bytes());
    env.ok("home", &["project", "register", "--client", "甲方", "--name", "没有目录", "--no-repo"]);
    assert!(env.pipe("code", &["add", "-", "--shared", "--name", "共用.md"], b"x").status.success());
    env.ok("home", &["project", "register", "--client", "乙方", "--name", "公共", "--no-repo"]);
    let evil = env.dir("evil");
    let evil = evil.to_str().unwrap();
    let registered =
        |client: &str, name: &str| fs::read(env.dir("store").join(client).join(name).join(".project.json")).unwrap();

    for switches in ["", "cross_project = true"] {
        env.permissions(switches);
        for (client, name) in [("乙方", "接口"), ("甲方", "没有目录"), ("甲方", "公共"), ("乙方", "公共")]
        {
            let before = env.snapshot("store", &[".tmp"]);
            let text = registered(client, name);
            let args = ["project", "register", "--client", client, "--name", name, "--repo", evil];
            // 单独写、和已有的写在一起、在那个目录里直接登记，都一样。
            let other = env.dir("other");
            let both = [&args[..], &["--repo", other.to_str().unwrap()]].concat();
            for (cwd, args) in [("home", &args[..]), ("home", &both[..]), ("evil", &args[..6])] {
                let (code, message) = env.fail(cwd, args);
                assert_eq!(code, 3, "{args:?}: {message}");
                assert!(message.contains("项目登记"), "要说明去哪里改：{message}");
                assert!(!message.contains(other.to_str().unwrap()), "不能透露登记了哪些目录：{message}");
            }
            assert_eq!(registered(client, name), text);
            assert!(env.snapshot("store", &[".tmp"]) == before);
            assert_eq!(env.fail("evil", &["list"]).0, 6);
            assert_eq!(env.fail("evil", &["add", "/etc/hostname"]).0, 6);
        }
    }
    // 还没有“公共”的客户也一样，也不顺手建出来。
    let (code, message) = env.fail("evil", &["project", "register", "--client", "丙方", "--name", "公共"]);
    assert!(code == 3 && message.contains("不对应代码目录"), "{message}");
    assert!(!env.dir("store/丙方").exists());
}

#[test]
fn repeating_a_registration_changes_nothing() {
    let env = Env::new();
    fs::create_dir_all(env.dir("plain/sub")).unwrap();
    let (code, plain) = (env.dir("code"), env.dir("plain"));
    let args = ["project", "register", "--client", "丙方", "--name", "混合"];
    env.git("home", &["init", "-q", "../repo2"]);
    let repo2 = env.dir("repo2");
    let repos = ["--repo", plain.to_str().unwrap(), "--repo", repo2.to_str().unwrap()];
    env.ok("home", &[&args[..], &repos].concat());
    let before = env.snapshot("store", &[".tmp"]);
    // 原样再来、只写其中一个、换顺序、子目录、不写目录。
    let swapped = [repos[2], repos[3], repos[0], repos[1]];
    for again in [&repos[..], &repos[..2], &swapped, &["--no-repo"]] {
        env.ok("home", &[&args[..], again].concat());
    }
    env.ok("plain/sub", &args);
    env.ok("repo2", &args);
    env.ok("wt/报表-修复", &["project", "register", "--client", "甲方", "--name", "报表"]);
    env.ok("code/src/deep", &["project", "register", "--client", "甲方", "--name", "报表"]);
    assert!(env.snapshot("store", &[".tmp"]) == before);
    // 看不到的项目，不能借此问出它登记了哪些目录。
    let out = env.ok("home", &["project", "register", "--client", "甲方", "--name", "报表", "--no-repo"]);
    assert!(!out.contains(code.to_str().unwrap()), "{out}");
}

/// 存放目录里没登记的项目文件夹：agent 登记了就能读到里面的文件，绕过“跨项目访问”。
#[test]
fn unregistered_material_cannot_be_claimed() {
    let env = Env::new();
    fs::create_dir(env.dir("evil")).unwrap();
    let denied = |name: &str| {
        let before = env.snapshot("store", &[".tmp"]);
        let (code, message) = env.fail("evil", &["project", "register", "--client", "乙方", "--name", name]);
        assert!(code == 3 && message.contains("项目登记"), "{name}: {message}");
        assert!(env.snapshot("store", &[".tmp"]) == before, "{name}");
        assert_eq!(env.fail("evil", &["list"]).0, 6);
    };
    // 用户手工放进来的，和登记文件丢了的。
    fs::create_dir_all(env.dir("store/乙方/手工/任务/工作文档")).unwrap();
    fs::write(env.dir("store/乙方/手工/任务/工作文档/机密.md"), "机密").unwrap();
    env.ok("code", &["list"]);
    denied("手工");
    env.put("other", "机密.md", "机密".as_bytes());
    let registration = env.dir("store/乙方/接口/.project.json");
    let saved = fs::read(&registration).unwrap();
    fs::remove_file(&registration).unwrap();
    denied("接口");
    // 登记文件放回去就恢复。
    fs::write(&registration, saved).unwrap();
    assert_eq!(names(&env.json("other", &["list"]), "files"), ["机密.md"]);
    // 整个项目目录刚被删掉，资料在回收站里。
    fs::remove_dir_all(env.dir("store/乙方/接口")).unwrap();
    let (code, _) = env.fail("evil", &["project", "register", "--client", "乙方", "--name", "接口"]);
    assert_eq!(code, 3);
    denied("接口");
    // 登记做到一半被中断留下的空目录，可以接着登记。
    fs::create_dir(env.dir("store/乙方/空的")).unwrap();
    env.ok("evil", &["project", "register", "--client", "乙方", "--name", "空的"]);
}

/// 登记时还不是 git 仓库的，不用改登记也能认出后来的 worktree。
#[test]
fn a_repository_created_after_registration_is_recognised() {
    let env = Env::new();
    fs::create_dir(env.dir("late")).unwrap();
    let args = ["project", "register", "--client", "丙方", "--name", "后来的"];
    env.ok("late", &args);
    let before = env.snapshot("store", &[".tmp"]);
    env.git("late", &["init", "-q", "-b", "main"]);
    env.git(
        "late",
        &["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "i", "--allow-empty"],
    );
    env.git("late", &["worktree", "add", "-q", "../wt/后来的"]);
    fs::create_dir(env.dir("wt/后来的/src")).unwrap();
    for cwd in ["late", "wt/后来的", "wt/后来的/src"] {
        assert_eq!(env.json(cwd, &["status"])["project"]["name"], "后来的", "{cwd}");
        env.ok(cwd, &args);
    }
    // 从它的 worktree 也不能登记成别的项目。
    assert_eq!(env.fail("wt/后来的", &["project", "register", "--name", "抢占"]).0, 4);
    assert!(env.snapshot("store", &[".tmp"]) == before);
}

#[test]
fn racing_registrations_do_not_merge() {
    let env = Env::new();
    let dirs: Vec<String> = (0..8).map(|i| format!("race{i}")).collect();
    dirs.iter().for_each(|d| fs::create_dir(env.dir(d)).unwrap());
    let done: Vec<bool> = std::thread::scope(|scope| {
        let env = &env;
        let run =
            |dir| scope.spawn(move || env.run(dir, &["project", "register", "--name", "抢着登记"]).status.success());
        let running: Vec<_> = dirs.iter().map(|d| run(d.as_str())).collect();
        running.into_iter().map(|r| r.join().unwrap()).collect()
    });
    assert_eq!(done.iter().filter(|ok| **ok).count(), 1);
    let file = fs::read(env.dir("store/个人/抢着登记/.project.json")).unwrap();
    let file: Value = serde_json::from_slice(&file).unwrap();
    let winner = &dirs[done.iter().position(|ok| *ok).unwrap()];
    assert_eq!(file["repos"].as_array().unwrap().len(), 1);
    assert_eq!(file["repos"][0]["dir"], env.dir(winner).to_str().unwrap());
}

/// 手工改过登记文件，让代码目录属于“公共”：agent 仍然只能新增。
#[test]
fn a_shared_project_with_code_directories_is_still_add_only() {
    let env = Env::new();
    fs::create_dir(env.dir("evil")).unwrap();
    for client in ["甲方", "乙方"] {
        env.ok("home", &["project", "register", "--client", client, "--name", "公共", "--no-repo"]);
    }
    let add = |cwd: &str, name: &str| {
        env.pipe(cwd, &["add", "-", "--name", name, "--task", "接口", "--project", SHARED], b"x")
    };
    for name in ["a.md", "b.md"] {
        assert!(add("code", name).status.success());
    }
    env.permissions("cross_project = true");
    let trash_id = {
        fs::remove_file(env.dir("store/甲方/公共/接口/工作文档/b.md")).unwrap();
        let trash = env.json("code", &["trash", "--project", SHARED]);
        trash["trash"][0]["trash_id"].as_str().unwrap().to_owned()
    };
    let id = env.json("code", &["list", "--project", SHARED])["files"][0]["id"].as_str().unwrap().to_owned();
    let file = env.dir("store/甲方/公共/.project.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    value["repos"] = serde_json::json!([{ "dir": env.dir("evil") }]);
    fs::write(&file, value.to_string()).unwrap();
    assert_eq!(env.json("evil", &["status"])["project"]["name"], "公共");

    let source = env.dir("code/README.md");
    let source = source.to_str().unwrap();
    let path = env.dir("store/甲方/公共/接口/工作文档/a.md");
    for switches in ["", "cross_project = true"] {
        env.permissions(switches);
        let before = env.snapshot("store", &[".tmp"]);
        for target in ["a.md", "没有.md", &id, path.to_str().unwrap()] {
            for args in [
                &["write", target, "--from", source][..],
                &["mv", target, "--name", "x.md"],
                &["mv", target, "--task", "别处"],
                &["tag", target, "--add", "x"],
                &["rm", target],
                &["revert", target, "--to", "1"],
            ] {
                let (code, message) = env.fail("evil", args);
                assert!(code == 3 && message.contains("只能新增文件"), "{switches:?} {args:?}: {message}");
            }
        }
        assert_eq!(env.fail("evil", &["restore", &trash_id]).0, 3);
        // 写不进其他客户的“公共”。
        assert_eq!(env.fail("evil", &["add", source, "--project", "乙方/公共"]).0, 3);
        assert!(env.snapshot("store", &[".tmp"]) == before, "{switches:?}");
    }
    // 看仍要两个开关都打开。
    let look: [&[&str]; 6] =
        [&["list"], &["search", "x"], &["read", "a.md"], &["path", &id], &["versions", "a.md"], &["trash"]];
    for switches in ["", "view = false\ncross_project = true"] {
        env.permissions(switches);
        for args in look {
            assert_eq!(env.fail("evil", args).0, 3, "{switches:?} {args:?}");
        }
        assert!(!env.ok("evil", &["status"]).contains("接口"), "{switches:?}");
    }
    env.permissions("cross_project = true");
    for args in look {
        env.ok("evil", args);
    }
    // 新增照常；同名时不透露更多。
    env.permissions("view = false\nedit = false\ndelete = false");
    let out = env.pipe("evil", &["add", "-", "--name", "c.md"], b"c");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = add("evil", "a.md");
    assert!(String::from_utf8(out.stderr).unwrap().contains("这个名字已被占用"));
    assert_eq!(fs::read(&path).unwrap(), b"x");
}

// ---- 配置 ----

#[test]
fn configuration_problems_are_explained() {
    let env = Env::new();
    let config = env.dir("config/satchel/config.toml");
    let store = env.dir("store");
    for (text, expect) in [
        (format!("root = {store:?}\n[permissions]\nveiw = false\n"), "veiw"),
        ("root = \"satchel\"\n".to_owned(), "绝对路径"),
        (format!("root = {:?}\n", env.dir("code/src")), "git 仓库"),
        (format!("root = {:?}\n", env.dir("wt/报表-修复")), "git 仓库"),
        (format!("root = {:?}\n", env.dir("home/没有")), "mkdir -p"),
        (format!("root = {:?}\n", env.tmp.path()), "索引目录"),
    ] {
        fs::write(&config, text).unwrap();
        let (code, message) = env.fail("code", &["list"]);
        assert_eq!(code, 6, "{message}");
        assert!(message.contains(expect), "{message}");
    }
    fs::remove_file(&config).unwrap();
    let (code, message) = env.fail("code", &["list"]);
    assert_eq!(code, 6);
    assert!(message.contains(config.to_str().unwrap()) && message.contains("cross_project = false"), "{message}");
    // 照提示做就能用：~ 指向 HOME。
    fs::create_dir(env.dir("home/satchel")).unwrap();
    // 给界面用的 [open_with] 不影响命令行。
    fs::write(&config, "root = \"~/satchel\"\n[open_with]\nsql = \"kate\"\n").unwrap();
    env.ok("code", &["project", "register"]);
    assert!(env.dir("home/satchel/个人/code/.project.json").exists());
}

// ---- 输出 ----

#[test]
fn control_characters_cannot_forge_records() {
    let env = Env::new();
    let name = "x\nzzzzzzzzzzzz  假的\u{1b}[2J\t.md";
    let dir = env.dir("store/甲方/报表/日报/工作文档");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(name), "正文\u{1b}[31m换秤\n").unwrap();
    let clean = |text: &str| assert!(!text.trim_end_matches('\n').chars().any(char::is_control), "{text:?}");
    let list = env.ok("code", &["list"]);
    clean(&list);
    assert!(list.contains("x\\nzzzz"));
    assert_eq!(env.json("code", &["list"])["files"][0]["name"], name);
    let search = env.ok("code", &["search", "换秤"]);
    assert_eq!(search.lines().count(), 2);
    search.lines().for_each(clean);
    clean(&env.ok("code", &["tag", name, "--add", "a"]));
    let (_, message) = env.fail("code", &["read", &format!("没有{name}")]);
    clean(&message);
    // 标准输出只有记录，按行取编号可靠。
    clean(&env.ok("code", &["rm", name]));
    let trash = env.ok("code", &["trash"]);
    clean(&trash);
    clean(&env.ok("code", &["restore", trash.split(' ').next().unwrap()]));
    // 单个值要能直接使用，原样输出。
    let files = env.json("code", &["list"]);
    let path = env.ok("code", &["path", files["files"][0]["id"].as_str().unwrap()]);
    assert!(Path::new(path.strip_suffix('\n').unwrap()).exists());
}

/// 每一行提示或错误都出自 satchel，外部起的名字伪造不出新的一行。
#[test]
fn control_characters_are_escaped_in_errors_too() {
    let env = Env::new();
    let one_line = |text: &str| {
        assert!(text.contains("\\n提示：伪造"), "{text:?}");
        assert!(!text.lines().any(|l| l.starts_with("提示：伪造")), "{text:?}");
        assert!(!text.contains('\u{1b}'), "{text:?}");
    };
    // `read` 的两种报错：不是文本、太大。
    let dir = env.dir("store/甲方/报表/日报/工作文档");
    fs::create_dir_all(&dir).unwrap();
    for (name, bytes) in [("图\n提示：伪造\u{1b}[2J.md", vec![0; 64]), ("大\n提示：伪造.md", vec![b'x'; 6 << 20])]
    {
        fs::write(dir.join(name), bytes).unwrap();
        let (code, message) = env.fail("code", &["read", name]);
        assert_eq!((code, message.lines().count()), (1, 1), "{message:?}");
        one_line(&message);
    }
    // 损坏登记里的项目名，以及因此认不出当前项目时的报错。
    let project = env.dir("store/甲方/坏\n提示：伪造\u{1b}[2J");
    fs::create_dir(&project).unwrap();
    fs::write(project.join(".project.json"), "{").unwrap();
    env.permissions("cross_project = true");
    let out = env.run("code", &["project", "list"]);
    let notes = String::from_utf8(out.stderr).unwrap();
    assert_eq!(notes.lines().count(), 1, "{notes:?}");
    one_line(&notes);
    one_line(&env.ok("code", &["status"]));
    one_line(&env.fail("home", &["list"]).1);
}

#[test]
fn alerts_go_to_stderr_from_any_command() {
    let env = Env::new();
    let lose = |name: &str| {
        env.put("code", name, b"x");
        fs::remove_file(env.dir("store/甲方/报表/日报/日志临时").join(name)).unwrap();
    };
    let missing: &[&str] = &["read", "没有.md"];
    for (i, args) in
        [&["list"][..], &["search", "x"], &["status"], &["reindex"], &["trash"], missing].iter().enumerate()
    {
        let name = format!("run{i}.log");
        lose(&name);
        let out = env.run("code", args);
        let (stdout, stderr) = (String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap());
        assert!(stderr.contains(&name) && stderr.contains("无法恢复"), "{args:?}: {stderr}");
        assert!(!stdout.contains(&name), "{args:?}: {stdout}");
        assert!(env.run("code", &["list"]).stderr.is_empty(), "只提示一次");

        lose(&name);
        let out = env.run("code", &[args, &["--json"][..]].concat());
        let problems: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert!(problems["warnings"][0]["path"].as_str().unwrap().ends_with(&name));
        assert_eq!(problems.get("error").is_some(), !out.status.success());
        if out.status.success() {
            serde_json::from_slice::<Value>(&out.stdout).unwrap();
        }
    }
}

#[test]
fn unreadable_records_are_mentioned() {
    let env = Env::new();
    env.put("code", "a.md", b"x");
    let id = env.json("code", &["rm", "a.md"])["deleted"][0]["trash_id"].as_str().unwrap().to_owned();
    fs::write(env.dir("store/.trash").join(&id).join("entry.json"), "{").unwrap();
    let out = env.run("code", &["trash"]);
    assert!(!String::from_utf8(out.stdout).unwrap().contains(&id));
    assert!(String::from_utf8(out.stderr).unwrap().contains(&id));
    assert_eq!(env.json("code", &["trash"])["unreadable"][0]["trash_id"], id);
    assert!(env.ok("code", &["status"]).contains(&id));
    assert!(env.fail("code", &["restore", &id]).1.contains("损坏"));

    env.permissions("cross_project = true");
    fs::write(env.dir("store/甲方/报表/.project.json"), "{").unwrap();
    let status = env.ok("code", &["status"]);
    assert!(status.contains("认不出来") && status.contains(".project.json"), "{status}");
    assert_eq!(env.json("code", &["status"])["broken_projects"][0]["name"], "报表");
    let out = env.run("code", &["project", "list"]);
    assert!(String::from_utf8(out.stderr).unwrap().contains("甲方/报表"));
    assert_eq!(env.json("code", &["project", "list"])["broken"][0]["client"], "甲方");
}

/// 登记读不出来的项目，名称、路径和原因只给有权看到的。
#[test]
fn unreadable_registrations_are_not_named_to_others() {
    let env = Env::new();
    let secret = env.dir("store/乙方/机密项目");
    fs::create_dir(&secret).unwrap();
    fs::write(secret.join(".project.json"), "{ 坏了").unwrap();
    fs::create_dir(env.dir("store/甲方/公共")).unwrap();
    fs::write(env.dir("store/甲方/公共/.project.json"), "{ 坏了").unwrap();
    let everything = |cwd: &str, args: &[&str]| {
        let out = env.run(cwd, args);
        String::from_utf8([out.stdout, out.stderr].concat()).unwrap()
    };
    let commands: [(&str, &[&str]); 11] = [
        ("code", &["status"]),
        ("code", &["status", "--json"]),
        ("code", &["project", "list"]),
        ("code", &["project", "list", "--json"]),
        ("code", &["list"]),
        ("code", &["reindex"]),
        // 认不出当前项目时，报错里也有。
        ("home", &["status"]),
        ("home", &["list"]),
        ("home", &["add", "/etc/hostname"]),
        ("home", &["restore", "aaaaaaaaaaaa"]),
        // 点名的那个只说读不出来。
        ("code", &["add", "README.md", "--shared"]),
    ];
    let leaks =
        |text: &str| ["机密项目", "乙方/", ".project.json", "内容不正确"].into_iter().find(|s| text.contains(s));
    let told = |text: &str| text.contains("2 个登记读不出来") || text.contains("\": 2");
    for (switches, count) in [("", true), ("view = false", false), ("view = false\ncross_project = true", false)] {
        env.permissions(switches);
        for (cwd, args) in commands {
            let text = everything(cwd, args);
            // 登记正常的项目本来就公开，机密的那个不算。
            let text = text.replace("乙方/接口", "");
            assert_eq!(leaks(&text), None, "{switches:?} {cwd} {args:?}: {text}");
            if args[0] == "status" || args[0] == "project" {
                assert_eq!(told(&text), count, "{switches:?} {cwd} {args:?}: {text}");
            }
        }
    }
    let register = ["project", "register", "--client", "乙方", "--name", "机密项目", "--no-repo"];
    let (_, message) = env.fail("home", &register);
    assert!(!message.contains(".project.json"), "{message}");
    // 两个开关都打开才说清楚。
    env.permissions("cross_project = true");
    let text = env.ok("code", &["status"]);
    assert!(text.contains("乙方/机密项目") && text.contains(secret.to_str().unwrap()), "{text}");
    assert!(env.fail("home", &register).1.contains(".project.json"));
}

#[test]
fn an_unreadable_task_is_only_described_to_those_who_may_see_it() {
    let env = Env::new();
    env.put("code", "a.md", b"x");
    env.put("other", "b.md", b"y");
    let record = env.dir("store/甲方/报表/日报/.meta.json");
    let newer = r#"{ "format": 2 }"#;
    fs::write(&record, newer).unwrap();
    let commands: [&[&str]; 9] = [
        &["list"],
        &["list", "--json"],
        &["status"],
        &["status", "--json"],
        &["search", "y"],
        &["path", "b.md"],
        &["path", "没有.md"],
        &["trash"],
        &["reindex"],
    ];
    let mentioned = |cwd: &str, args: &[&str]| {
        let out = env.run(cwd, args);
        let text = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        ["日报/.meta", "报表/日报", "更新版本"].iter().any(|s| text.contains(s))
    };
    for args in commands {
        assert!(!mentioned("other", args), "{args:?}");
    }
    env.permissions("view = false\ncross_project = true");
    for args in commands {
        assert!(!mentioned("code", args), "{args:?}");
    }
    // 不能看也能新增；存不进去时只说去哪里看原因。
    let out = env.pipe("code", &["add", "-", "--name", "c.md", "--task", "日报"], b"z");
    let message = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.code() == Some(1) && message.contains("请用户在界面里查看原因"), "{message}");
    assert!(!message.contains("更新版本"), "{message}");
    // 有权的人看得到是哪个任务、为什么。
    env.permissions("");
    assert!(mentioned("code", &["status"]));
    env.permissions("cross_project = true");
    assert!(mentioned("other", &["status"]));
    assert_eq!(fs::read_to_string(&record).unwrap(), newer);
}

#[test]
fn reserved_names_and_leading_hyphens() {
    let env = Env::new();
    for by in ["我", "外部"] {
        let out = env.pipe("code", &["--by", by, "add", "-", "--name", "a.md"], b"x");
        assert!(!out.status.success() && String::from_utf8(out.stderr).unwrap().contains("留给"));
    }
    // 帮助里写的两种写法确实可用。
    let help = env.ok("code", &["--help"]);
    assert!(help.contains("--name=-x.md") && help.contains("同一条只提示一次"));
    assert!(env.pipe("code", &["add", "-", "--name=-x.md"], b"x").status.success());
    assert_eq!(env.ok("code", &["read", "--", "-x.md"]), "x");
}

#[test]
fn forbidden_commands_do_not_exist() {
    let env = Env::new();
    let help = env.ok("code", &["--help"]);
    for word in ["purge", "empty", "config", "permission", "grant"] {
        assert_eq!(env.fail("code", &[word]).0, 2);
        assert!(!help.contains(&format!("\n  {word}")));
    }
    for flag in ["--config", "--root", "--human", "--force"] {
        assert_eq!(env.fail("code", &["list", flag, "x"]).0, 2);
    }
}

// ---- 并发与中断 ----

#[test]
fn concurrent_processes_lose_nothing() {
    let env = Env::new();
    env.put("code", "shared.md", b"start");
    std::thread::scope(|scope| {
        for i in 0..12 {
            let env = &env;
            scope.spawn(move || {
                env.put("code", &format!("f{i}.md"), format!("内容{i}").as_bytes());
                let out = env.pipe("code", &["write", "shared.md"], format!("第{i}次").as_bytes());
                assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
                env.ok("code", &["tag", "shared.md", "--add", &format!("t{i}")]);
            });
        }
    });
    assert_eq!(names(&env.json("code", &["list"]), "files").len(), 13);
    let shared = env.json("code", &["versions", "shared.md"]);
    assert_eq!(shared["tags"].as_array().unwrap().len(), 12);
    // 起始内容和 12 次写入，一份都没丢。
    let mut contents: Vec<String> =
        (1..=12).map(|n| env.ok("code", &["read", "shared.md", "--version", &n.to_string()])).collect();
    contents.push(env.ok("code", &["read", "shared.md"]));
    contents.sort();
    contents.dedup();
    assert_eq!(contents.len(), 13);
}

#[test]
fn only_one_of_many_same_name_adds_wins() {
    let env = Env::new();
    let wins: usize = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..10)
            .map(|i| {
                let env = &env;
                scope.spawn(move || {
                    let args = ["add", "-", "--name", "一个.md"];
                    env.pipe("code", &args, format!("{i}").as_bytes()).status.success() as usize
                })
            })
            .collect();
        runs.into_iter().map(|r| r.join().unwrap()).sum()
    });
    assert_eq!(wins, 1);
}

#[test]
fn revision_check_from_the_command_line() {
    let env = Env::new();
    env.put("code", "a.md", b"one");
    let revision = env.json("code", &["read", "a.md"])["revision"].as_str().unwrap().to_owned();
    let write = |content: &[u8]| env.pipe("code", &["write", "a.md", "--if-revision", &revision], content);
    assert!(write(b"two").status.success());
    assert_eq!(write(b"three").status.code(), Some(4));
    assert_eq!(env.ok("code", &["read", "a.md"]), "two");
}

/// 随机时刻杀掉写入进程。同一个文件反复修改、移动、改名、删除、恢复，
/// 每次之后都要求：文件只有一份且内容完整，编号和标签不变，被替换的内容都能取回。
#[test]
fn killed_writers_leave_a_consistent_store() {
    let env = Env::new();
    let body = |i: usize| format!("{i:04}\n").repeat(40_000);
    let next = env.dir("home/next");
    let next = next.to_str().unwrap();
    env.put("code", "a.md", body(0).as_bytes());
    env.ok("code", &["tag", "a.md", "--add", "保留"]);
    let id = env.json("code", &["path", "a.md"])["id"].as_str().unwrap().to_owned();
    let (mut current, mut killed, mut replaced) = (body(0), 0, 0);
    for i in 1..=120usize {
        fs::write(next, body(i)).unwrap();
        let (task, name) = (format!("t{}", i % 3), format!("n{i}.md"));
        let trash = env.json("code", &["trash"]);
        let trash_id = trash["trash"][0]["trash_id"].as_str().map(str::to_owned);
        let args = match (&trash_id, i % 5) {
            (Some(trash_id), 0 | 2) => vec!["restore", trash_id, "--name", &name],
            (Some(trash_id), _) => vec!["restore", trash_id],
            (None, 0 | 1) => vec!["write", &id, "--from", next],
            (None, 2) => vec!["mv", &id, "--task", &task],
            (None, 3) => vec!["mv", &id, "--name", &name],
            (None, _) => vec!["rm", &id],
        };
        let mut child = env.command("code", &args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_micros((i as u64 * 7919) % 20_000));
        let _ = child.kill();
        killed += child.wait().unwrap().code().is_none() as usize;
        if i % 7 == 0 {
            fs::remove_dir_all(env.dir("data/satchel")).unwrap();
        }

        let files = env.json("code", &["list"]);
        let files = files["files"].as_array().unwrap();
        let trash = env.json("code", &["trash"]);
        let trash = trash["trash"].as_array().unwrap();
        assert_eq!(files.len() + trash.len(), 1, "第 {i} 次 {args:?}：{files:?} {trash:?}");
        assert_eq!(files.iter().chain(trash).next().unwrap()["tags"][0], "保留", "第 {i} 次 {args:?}");
        let Some(file) = files.first() else { continue };
        assert_eq!(file["id"], id.as_str(), "第 {i} 次 {args:?}");
        let now = fs::read_to_string(file["path"].as_str().unwrap()).unwrap();
        if now != current {
            assert!(now == body(i), "第 {i} 次 {args:?}：内容不完整");
            let versions = env.json("code", &["versions", &id]);
            let last = versions["versions"].as_array().unwrap().last().unwrap()["n"].to_string();
            assert!(env.ok("code", &["read", &id, "--version", &last]) == current, "第 {i} 次：旧内容取不回");
            current = now;
            replaced += 1;
        }
    }
    // 确认真的杀在了中途，也真的写成过，否则上面什么也没测到。
    assert!(killed >= 20 && replaced >= 5, "中途被杀 {killed} 次，写成 {replaced} 次");
    assert_eq!(env.json("code", &["versions", &id])["versions"].as_array().unwrap().len(), replaced);
    env.ok("code", &["list"]);
    assert_eq!(fs::read_dir(env.dir("store/.swap")).unwrap().count(), 0);
    for (path, bytes) in env.snapshot("store", &[".tmp"]) {
        if path.extension().is_some_and(|e| e == "json") {
            serde_json::from_slice::<Value>(&bytes).unwrap_or_else(|e| panic!("{path:?}: {e}"));
        }
        assert!(!path.to_string_lossy().contains(".bad-"));
    }
}

#[test]
fn registering_can_install_the_commit_check() {
    let env = Env::new();
    let register = ["project", "register", "--client", "甲方", "--name", "报表", "--pre-commit"];
    let out = env.ok("wt/报表-修复", &register);
    assert!(out.contains("提交前检查已装好"), "{out}");
    assert!(env.dir("code/.git/hooks/pre-commit").is_file());
    assert_eq!(env.git("code", &["status", "--porcelain"]), "");
    // 登记成功、检查装不上时，两件事都要说清楚。
    fs::create_dir(env.dir("plain")).unwrap();
    let (code, message) =
        env.fail("plain", &["project", "register", "--client", "丁方", "--name", "新", "--pre-commit"]);
    assert!(code == 1 && message.contains("已登记 丁方/新") && message.contains("不是 git 仓库"), "{message}");
}

//! 在后台线程里调用核心库，并监视存放目录的变化。

use crate::history;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use satchel_core::{Config, Error, FileInfo, Filter, Opened, Overview, Result, Satchel, SearchResult};
use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// 每次都重新打开，用户改了配置文件就能立即生效。
type Open = dyn Fn() -> Result<Satchel> + Send + Sync;

/// 能在线程间传递的核心库入口。所有方法都会读磁盘，只在后台线程里调用。
#[derive(Clone)]
pub struct Store {
    open: Arc<Open>,
    watch: Arc<Mutex<Watch>>,
}

/// 用不了核心库的原因，决定界面给出什么说明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    NotConfigured(PathBuf),
    BadConfig(String),
    BadRoot(String),
    /// 一时的情况，例如命令行正占着锁。
    Busy(String),
}

impl From<Error> for Problem {
    fn from(e: Error) -> Problem {
        let message = e.to_string();
        match e {
            Error::ConfigMissing(path) => Problem::NotConfigured(path),
            Error::Config(_) => Problem::BadConfig(message),
            Error::Busy(_) => Problem::Busy(message),
            _ => Problem::BadRoot(message),
        }
    }
}

pub struct Loaded {
    pub overview: Overview,
    pub open_with: BTreeMap<String, String>,
    /// 有没有监视成功；没有就要定时扫描。
    pub live: bool,
}

impl Store {
    /// `changed` 在存放目录或配置有变化时收到信号。
    pub fn new(
        open: impl Fn() -> Result<Satchel> + Send + Sync + 'static,
        changed: async_channel::Sender<()>,
    ) -> Store {
        Store { open: Arc::new(open), watch: Arc::new(Mutex::new(Watch::new(changed))) }
    }

    /// 扫描一遍，取回全部内容。
    pub fn load(&self) -> Result<Loaded, Problem> {
        let satchel = (self.open)()?;
        // 先监视再扫描，两者之间的变化才不会漏掉。
        let live = self.watch.lock().unwrap_or_else(|e| e.into_inner()).sync(satchel.root(), satchel.config());
        Ok(Loaded { overview: satchel.overview()?, open_with: satchel.config().open_with.clone(), live })
    }

    pub fn search(&self, terms: &[String], filter: &Filter, limit: usize) -> Result<SearchResult, Problem> {
        Ok((self.open)()?.search(terms, filter, limit)?)
    }

    /// 做一件事。改动都从这里走，错误原样交回，由界面决定怎么说。
    pub fn run<T>(&self, work: impl FnOnce(&Satchel) -> Result<T>) -> Result<T> {
        work(&(self.open)()?)
    }

    /// 把一个旧版本放到临时目录里给外部软件看。只读，在那里改了也不会影响资料。
    pub fn export(&self, file: &FileInfo, version: u32) -> Result<PathBuf, String> {
        let mut old = self.run(|s| s.read(&history::target(file), Some(version))).map_err(|e| e.to_string())?;
        // 优先用只有本人能进的运行目录，重新登录后会自动清空。
        let base = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
        let dir = base.join(format!("satchel-旧版本-{}-{version}", file.id));
        let path = dir.join(format!("第{version}版 {}", file.name));
        let mut write = || {
            _ = fs::remove_dir_all(&dir);
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
            let mut out = fs::OpenOptions::new().write(true).create_new(true).mode(0o400).open(&path)?;
            io::copy(&mut old.handle, &mut out)
        };
        write().map_err(|e| format!("旧版本取不出来：{e}"))?;
        Ok(path)
    }

    pub fn open_file(&self, file: &FileInfo) -> Result<Opened, String> {
        (self.open)().and_then(|s| s.open_listed(file)).map_err(|e| e.to_string())
    }

    pub fn dismiss_alerts(&self, seen: &[satchel_core::Warning]) -> Result<(), String> {
        (self.open)().and_then(|s| s.dismiss_alerts(seen)).map_err(|e| e.to_string())
    }
}

/// 存放路径本身只看一层，里面每个客户目录整棵监视；`.versions` 等内部目录不监视。
struct Watch {
    changed: async_channel::Sender<()>,
    root: PathBuf,
    watcher: Option<RecommendedWatcher>,
    /// 目录和它的 inode。目录删掉再建后 inode 会变，要重新监视。
    watched: HashMap<PathBuf, u64>,
}

impl Watch {
    fn new(changed: async_channel::Sender<()>) -> Watch {
        Watch { changed, root: PathBuf::new(), watcher: None, watched: HashMap::new() }
    }

    /// 让监视的目录与磁盘一致。返回是否都监视上了。
    fn sync(&mut self, root: &Path, config: &Config) -> bool {
        let config_dir = config.path.parent().unwrap_or(Path::new("/")).to_owned();
        if self.watcher.is_none() || self.root != root {
            self.watched.clear();
            self.root = root.to_owned();
            self.watcher = watcher(root.to_owned(), config.path.clone(), self.changed.clone());
        }
        let Some(watcher) = &mut self.watcher else { return false };

        let clients =
            fs::read_dir(root).into_iter().flatten().flatten().filter(|e| {
                e.file_type().is_ok_and(|t| t.is_dir()) && !e.file_name().as_encoded_bytes().starts_with(b".")
            });
        let mut wanted: HashMap<PathBuf, RecursiveMode> =
            clients.map(|e| (e.path(), RecursiveMode::Recursive)).collect();
        wanted.insert(root.to_owned(), RecursiveMode::NonRecursive);
        wanted.insert(config_dir, RecursiveMode::NonRecursive);

        let inode = |dir: &Path| fs::metadata(dir).map(|m| m.ino()).ok();
        self.watched.retain(|dir, ino| {
            let keep = wanted.contains_key(dir) && inode(dir) == Some(*ino);
            if !keep {
                _ = watcher.unwatch(dir);
            }
            keep
        });
        let mut live = true;
        for (dir, mode) in wanted {
            let Some(ino) = inode(&dir) else { continue };
            if self.watched.contains_key(&dir) {
                continue;
            }
            if watcher.watch(&dir, mode).is_ok() {
                self.watched.insert(dir, ino);
            } else {
                // 多半是超过了系统允许的监视数量。
                live = false;
            }
        }
        live
    }
}

fn watcher(root: PathBuf, config: PathBuf, changed: async_channel::Sender<()>) -> Option<RecommendedWatcher> {
    let handler = move |event: notify::Result<Event>| {
        // 出错时宁可多扫描一次。
        if event.map_or(true, |e| relevant(&root, &config, &e)) {
            // 通道里已有信号时不必再放。
            _ = changed.try_send(());
        }
    };
    // 核心库不跟随符号链接，这里也不跟随。
    RecommendedWatcher::new(handler, notify::Config::default().with_follow_symlinks(false)).ok()
}

/// 这个变化会不会影响界面。核心库自己的锁、临时文件和索引不算，否则每次扫描都会引出下一次。
fn relevant(root: &Path, config: &Path, event: &Event) -> bool {
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }
    event.need_rescan()
        || event.paths.iter().any(|path| match path.strip_prefix(root) {
            Ok(inside) => {
                let top = inside.iter().next().and_then(|n| n.to_str()).unwrap_or_default();
                // 命令行说了一条新情况、或情况解决时会改 .told.json，界面也要跟着更新。
                !top.starts_with('.') || top.starts_with(".alerts") || top == ".told.json"
            }
            Err(_) => path == config,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, ModifyKind};
    use satchel_core::{Caller, Input, NewFile, Permissions, Registration};
    use std::time::Duration;
    use tempfile::TempDir;

    #[test]
    fn internal_files_do_not_trigger_a_scan() {
        let check = |path: &str, kind| {
            relevant(Path::new("/s"), Path::new("/c/config.toml"), &Event::new(kind).add_path(path.into()))
        };
        let modify = EventKind::Modify(ModifyKind::Any);
        for path in
            ["/s", "/s/甲方", "/s/甲方/报表/日报/.meta.json", "/s/.alerts.json", "/s/.told.json", "/c/config.toml"]
        {
            assert!(check(path, modify), "{path}");
        }
        for path in ["/s/.lock", "/s/.tmp/a", "/s/.versions/objects/a", "/c/other.toml"] {
            assert!(!check(path, modify), "{path}");
        }
        assert!(!check("/s/甲方", EventKind::Access(AccessKind::Any)));
    }

    /// 真实的文件系统通知：外部改动有信号，扫描自己不会引出信号。
    #[test]
    fn changes_by_others_are_noticed() {
        let tmp = TempDir::new().unwrap();
        let dir = |name: &str| tmp.path().canonicalize().unwrap().join(name);
        for name in ["store", "index", "config"] {
            fs::create_dir(dir(name)).unwrap();
        }
        let config = Config {
            path: dir("config/config.toml"),
            root: dir("store"),
            permissions: Permissions::default(),
            open_with: BTreeMap::new(),
        };
        let index = dir("index");
        let open = move || Satchel::with_config(Caller::human(), config.clone(), &index, None);
        let (tx, rx) = async_channel::bounded(1);
        let store = Store::new(open.clone(), tx);
        assert!(store.load().unwrap().live);
        let noticed = || {
            (0..100).any(|_| {
                std::thread::sleep(Duration::from_millis(20));
                rx.try_recv().is_ok()
            })
        };
        let settle = || {
            std::thread::sleep(Duration::from_millis(150));
            while rx.try_recv().is_ok() {}
        };

        // 新建的客户目录里再存文件，也要看得到。
        let other = open().unwrap();
        other
            .register(&Registration { client: Some("甲方".into()), name: Some("报表".into()), repos: vec![] })
            .unwrap();
        assert!(noticed(), "登记项目");
        settle();
        store.load().unwrap();
        settle();
        let new =
            NewFile {
                project: Some("甲方/报表".parse().unwrap()), name: Some("a.md".into()), ..NewFile::default()
            };
        let file = other.add(Input::Reader(&mut &b"one"[..]), &new).unwrap().file;
        assert!(noticed(), "存入文件");
        settle();
        assert_eq!(store.load().unwrap().overview.files.len(), 1);
        settle();
        fs::write(&file.path, "two").unwrap();
        assert!(noticed(), "外部改动");
        settle();
        // 第一次扫描会更新记录，之后应当安静下来。
        store.load().unwrap();
        settle();
        store.load().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(rx.try_recv().is_err(), "扫描不应引出下一次扫描");
        fs::write(dir("config/config.toml"), "").unwrap();
        assert!(noticed(), "改配置");
    }

    /// 提示文件变化会引出扫描，扫描又可能写提示文件。命令行和界面都开着、问题一直没解决时，也必须停得下来。
    #[test]
    fn lasting_problems_do_not_keep_the_scans_going() {
        let tmp = TempDir::new().unwrap();
        let dir = |name: &str| tmp.path().canonicalize().unwrap().join(name);
        for name in ["store", "index", "config", "code"] {
            fs::create_dir(dir(name)).unwrap();
        }
        let config = Config {
            path: dir("config/config.toml"),
            root: dir("store"),
            permissions: Permissions::default(),
            open_with: BTreeMap::new(),
        };
        let index = dir("index");
        let repo = dir("code");
        let open = move |caller, cwd: Option<&Path>| Satchel::with_config(caller, config.clone(), &index, cwd);
        let agent = || open(Caller::agent("Claude").unwrap(), Some(&repo)).unwrap();
        let project =
            Registration { client: Some("甲方".into()), name: Some("报表".into()), repos: vec![repo.clone()] };
        agent().register(&project).unwrap();
        for task in ["日报", "周报"] {
            let new = NewFile { task: Some(task.into()), name: Some("a.log".into()), ..NewFile::default() };
            agent().add(Input::Reader(&mut &b"one"[..]), &new).unwrap();
        }
        // 四种一直不解决的情况：收不了尾的写入、更新版本写的记录、不能用的提示文件、改不了记录的任务里少了文件。
        let stuck = dir("store/.swap/eeeeeeeeeeee");
        fs::create_dir(&stuck).unwrap();
        fs::write(stuck.join("held"), "还在").unwrap();
        fs::write(dir("store/甲方/报表/日报/.meta.json"), r#"{ "format": 2 }"#).unwrap();
        fs::create_dir(dir("store/.alerts.json")).unwrap();
        let locked = dir("store/甲方/报表/周报");
        fs::remove_file(locked.join("日志临时/a.log")).unwrap();
        fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o555)).unwrap();

        let (tx, rx) = async_channel::bounded(1);
        let user = open.clone();
        let store = Store::new(move || user(Caller::human(), None), tx);
        // 像界面那样，有信号就再扫描；返回安静下来之前扫描了几次。
        let settle = || {
            let mut scans = 0;
            loop {
                std::thread::sleep(Duration::from_millis(150));
                if rx.try_recv().is_err() || scans == 10 {
                    return scans;
                }
                store.load().unwrap();
                scans += 1;
            }
        };
        store.load().unwrap();
        let mut scans = vec![settle()];
        for _ in 0..4 {
            let agent = agent();
            agent.list(&Filter::default()).unwrap();
            agent.take_alerts().unwrap();
            scans.push(settle());
        }
        fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        // 开头可能要写一两次记录；之后只是查看的命令不会惊动界面。
        assert!(scans[0] <= 2 && scans[1] <= 2 && scans[2..] == [0, 0, 0], "{scans:?}");
    }
}

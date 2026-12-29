//! 存放路径的磁盘结构：初始化、锁、基线与旧版本、回收站。
//!
//! ```text
//! <root>/
//!   .satchel.json              标记这是 Satchel 的存放目录
//!   .lock  .tmp/               进程锁；写到一半的文件
//!   .swap/                     正在替换的文件，中断后据此收尾
//!   .alerts.json               用户还没在界面上看过的事件；它不能用时另记在 .alerts-*.json
//!   .told.json                 命令行已经说过、现在仍没解决的情况，解决后去掉
//!   .versions/objects/ab/<哈希>  每份内容存一次：既是当前内容的基线，也是旧版本
//!   .versions/files/<编号>.json 每个文件的版本记录
//!   .trash/<编号>/entry.json, file/<文件名>
//!   <客户>/<项目>/.project.json  项目登记
//!   <客户>/<项目>/<任务>/.meta.json
//! ```

use crate::{
    error::{Error, IoContext, Result},
    fsx::{self, FORMAT, Staged},
    git,
    names::{ProjectName, StorePath, is_log, printable, shown},
    scan::Warning,
};
use jiff::Timestamp;
use rustix::fs::OFlags;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions, Permissions, TryLockError},
    io,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// 平时只用第一个。它读不了或由更新版本写入时不动它，改记到第二个里；
/// 都不能用时再另建 `.alerts-<编号>.json`。
const ALERT_FILES: [&str; 2] = [".alerts.json", ".alerts-more.json"];
/// 命令行说过、用户还没在界面上看过的，全部提示文件加起来最多留这么多条。
const TOLD_ALERTS: usize = 200;

/// 换到别处之后，留在旧存放目录里的说明。
pub(crate) const MOVED: &str = ".moved.json";

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct MovedRecord {
    pub format: u32,
    pub id: String,
    pub to: PathBuf,
    pub at: Timestamp,
}

/// 超过这个大小的文件不留版本。
pub const VERSION_SIZE_LIMIT: u64 = 50 * 1024 * 1024;
const LOCK_TIMEOUT: Duration = Duration::from_secs(30);

pub fn keeps_versions(name: &str, size: u64) -> bool {
    size <= VERSION_SIZE_LIMIT && !is_log(name)
}

/// `.meta.json` 里每个文件的附加信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub id: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// 谁存入的。
    pub source: String,
    pub added_at: Timestamp,
    pub changed_at: Timestamp,
    pub changed_by: String,
    pub hash: String,
    pub size: u64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct TaskMeta {
    pub format: u32,
    pub files: BTreeMap<String, Entry>,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct History {
    pub format: u32,
    pub versions: Vec<VersionRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionRecord {
    pub n: u32,
    pub hash: String,
    pub size: u64,
    /// 这份内容是何时、由谁写下的。
    pub written_at: Timestamp,
    pub written_by: String,
    pub replaced_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct TrashRecord {
    pub format: u32,
    pub path: String,
    pub entry: Entry,
    pub deleted_at: Timestamp,
    pub deleted_by: String,
    /// 不是经 Satchel 删除，而是扫描时发现文件没了，用基线补存的。
    pub external: bool,
    /// 正在换名恢复到这里；中断后据此认回编号和标签。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restoring_to: Option<String>,
}

/// 扫描时发现的、只会出现一次的事件。先落盘，等有权看到的人运行命令时再给出。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Alert {
    /// 相对存放路径的位置，权限过滤靠它；空的表示与具体项目无关。
    pub path: String,
    pub message: String,
    /// 命令行已经说过。agent 知道了不等于用户知道了，所以还要留到用户在界面上看过。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub told: bool,
    /// 什么时候说的，太多时先去掉最早的。旧文件里没有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told_at: Option<Timestamp>,
}

impl PartialEq for Alert {
    fn eq(&self, other: &Alert) -> bool {
        (&self.path, &self.message) == (&other.path, &other.message)
    }
}

impl Alert {
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Alert {
        Alert { path: path.into(), message: message.into(), told: false, told_at: None }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct AlertFile {
    format: u32,
    alerts: Vec<Alert>,
}

/// 说过的、仍没解决的情况：位置和内容。
#[derive(Default, Serialize, Deserialize)]
struct ToldFile {
    format: u32,
    told: BTreeSet<(String, String)>,
}

/// 读不出来的回收站条目。
#[derive(Debug, Clone)]
pub(crate) struct BrokenTrash {
    pub id: String,
    pub dir: PathBuf,
    /// 记录坏了一部分、仍看得出属于哪个项目时才有。
    pub project: Option<ProjectName>,
}

pub(crate) struct TrashItem {
    pub id: String,
    pub record: TrashRecord,
    pub path: StorePath,
    pub content: PathBuf,
    /// 删除或恢复做到一半被中断时，记录还在而内容不在这里。
    pub present: bool,
}

#[derive(Serialize, Deserialize)]
struct Marker {
    format: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct Layout {
    pub root: PathBuf,
}

impl Layout {
    pub fn open(configured: &Path) -> Result<Layout> {
        let root = match configured.canonicalize() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(Error::BadRoot(format!(
                    "存放路径 {} 不存在。如果它在外接磁盘上，请先挂载；否则由用户新建：mkdir -p '{}'",
                    configured.display(),
                    configured.display()
                )));
            }
            other => other.at("打开存放路径", configured)?,
        };
        if !root.is_dir() {
            return Err(Error::BadRoot(format!("存放路径 {} 不是目录", root.display())));
        }
        if root.to_str().is_none() {
            return Err(Error::BadRoot("存放路径不是 UTF-8，无法使用".into()));
        }
        check_moved(&root)?;
        if let Some(repo) = git::enclosing(&root) {
            return Err(Error::BadRoot(format!(
                "存放路径 {} 位于 git 仓库 {} 内。请用户在配置里换一个仓库之外的目录",
                root.display(),
                repo.display()
            )));
        }
        let layout = Layout { root };
        layout.init()?;
        Ok(layout)
    }

    fn init(&self) -> Result<()> {
        let marker = self.root.join(".satchel.json");
        let known = match fsx::read_json::<Marker>(&marker) {
            Err(Error::Corrupt(message)) => {
                return Err(Error::BadRoot(format!(
                    "{message}。资料没有受影响；请用户把这个文件的内容改成 {{\"format\": {FORMAT}}}"
                )));
            }
            other => other?.is_some(),
        };
        if !known {
            // 误把主目录之类填成存放路径时，不能把里面的文件都当成资料收进来。
            let entries = fs::read_dir(&self.root).at("读取目录", &self.root)?;
            if entries.flatten().any(|e| !e.file_name().as_encoded_bytes().starts_with(b".")) {
                if self.root.join(".versions/objects").is_dir() {
                    return Err(Error::BadRoot(format!(
                        "存放目录 {} 里的 .satchel.json 不见了，其余资料没有受影响。\
                         请用户新建这个文件，内容写 {{\"format\": {FORMAT}}}",
                        self.root.display()
                    )));
                }
                return Err(Error::BadRoot(format!(
                    "{} 里已有其他文件，又没有 .satchel.json，不像是 Satchel 的存放目录。\
                     请用户换一个空目录；如果是从别处复制来的，请连同点开头的隐藏文件一起复制",
                    self.root.display()
                )));
            }
        }
        for dir in [".tmp", ".swap", ".trash", ".versions", ".versions/objects", ".versions/files"] {
            self.ensure_dir(&self.root.join(dir))?;
        }
        if !known {
            fsx::write_json(&self.tmp(), &marker, &Marker { format: FORMAT })?;
        }
        Ok(())
    }

    pub fn tmp(&self) -> PathBuf {
        self.root.join(".tmp")
    }

    pub fn swap(&self) -> PathBuf {
        self.root.join(".swap")
    }

    // ---- 一次性事件 ----

    pub fn has_alerts(&self) -> bool {
        !self.alert_files().is_empty()
    }

    /// 已有的提示文件，常用的两个在前。
    fn alert_files(&self) -> Vec<String> {
        let names = fs::read_dir(&self.root).into_iter().flatten().flatten();
        let mut found: Vec<String> = names
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| ALERT_FILES.contains(&n.as_str()) || (n.starts_with(".alerts-") && n.ends_with(".json")))
            .collect();
        found.sort_by_key(|n| (ALERT_FILES.iter().position(|f| f == n).unwrap_or(ALERT_FILES.len()), n.clone()));
        found
    }

    /// 坏了的提示文件另存起来，返回仍然不能用的。提示文件的问题不能挡住命令。
    pub fn check_alert_files(&self) -> Vec<Warning> {
        let check = |name: &String| {
            let problem = match fsx::read_json::<AlertFile>(&self.root.join(name)) {
                Ok(_) => return None,
                Err(Error::Corrupt(_)) => self.update_alerts(name, |_| {}).err()?,
                Err(e) => e,
            };
            let message = format!("有提示没能取出，文件保留未动：{problem}");
            Some(Warning { path: String::new(), message, urgent: true })
        };
        self.alert_files().iter().filter_map(check).collect()
    }

    /// 要在造成事件的改动落盘之前调用，这样中途被杀也不会漏掉；重复的只记一次。
    pub fn add_alerts(&self, new: &[Alert]) -> Result<()> {
        let files = self.alert_files();
        let known: Vec<Alert> = files
            .iter()
            .filter_map(|name| fsx::read_json::<AlertFile>(&self.root.join(name)).ok()?)
            .flat_map(|file| file.alerts)
            // 说过之后又发生一次，要重新说。
            .filter(|a| !a.told)
            .collect();
        let mut fresh: Vec<Alert> = Vec::new();
        for alert in new {
            if !known.contains(alert) && !fresh.contains(alert) {
                fresh.push(alert.clone());
            }
        }
        if fresh.is_empty() {
            return Ok(());
        }
        let others = files.into_iter().filter(|n| !ALERT_FILES.contains(&n.as_str()));
        for name in ALERT_FILES.map(str::to_owned).into_iter().chain(others) {
            let add = |alerts: &mut Vec<Alert>| {
                alerts.retain(|a| !fresh.contains(a));
                alerts.extend_from_slice(&fresh);
            };
            if self.update_alerts(&name, add).is_ok() {
                return Ok(());
            }
        }
        self.update_alerts(&format!(".alerts-{}.json", fsx::new_id()), |alerts| alerts.extend(fresh))
    }

    /// 只看不取。
    pub fn peek_alerts(&self) -> Vec<Alert> {
        let mut out: Vec<Alert> = Vec::new();
        for name in self.alert_files() {
            // 读不了的由 check_alert_files 说明。
            let read = fsx::read_json::<AlertFile>(&self.root.join(&name));
            for alert in read.ok().flatten().unwrap_or_default().alerts {
                if !out.contains(&alert) {
                    out.push(alert);
                }
            }
        }
        out
    }

    /// 给出 `wanted` 选中、还没说过的，并记下已经说过。调用方要持有锁。
    pub fn tell_alerts(&self, wanted: impl Fn(&Alert) -> bool) -> Vec<Alert> {
        let mut out: Vec<Alert> = Vec::new();
        let now = Timestamp::now();
        let mut told: Vec<(Option<Timestamp>, String)> = Vec::new();
        for name in self.alert_files() {
            // 读不了的由 check_alert_files 说明。
            let Ok(Some(file)) = fsx::read_json::<AlertFile>(&self.root.join(&name)) else { continue };
            let new = |a: &Alert| !a.told && wanted(a);
            // 一份文件坏过又恢复时，同一条可能两份里都有。
            for alert in file.alerts.iter().filter(|a| new(a)) {
                if !out.contains(alert) {
                    out.push(alert.clone());
                }
            }
            let when =
                file.alerts.iter().filter(|a| a.told || new(a)).map(|a| if a.told { a.told_at } else { Some(now) });
            told.extend(when.map(|at| (at, name.clone())));
            if file.alerts.iter().any(new) {
                // 记不下来的话，下次会再说一遍，好过没说。
                let _ = self.update_alerts(&name, |alerts| {
                    for alert in alerts.iter_mut().filter(|a| new(a)) {
                        (alert.told, alert.told_at) = (true, Some(now));
                    }
                });
            }
        }
        // 从不打开界面的话没人来清，只留最近说的；没说过的一条也不能少。
        let excess = told.len().saturating_sub(TOLD_ALERTS);
        told.sort_by_key(|(at, _)| *at);
        told.truncate(excess);
        let mut spare: BTreeMap<String, usize> = BTreeMap::new();
        for (_, name) in told {
            *spare.entry(name).or_default() += 1;
        }
        for (name, count) in spare {
            // 每份文件里去掉的正是它最早的几条。
            let _ = self.update_alerts(&name, |alerts| {
                let mut oldest: Vec<usize> = (0..alerts.len()).filter(|&i| alerts[i].told).collect();
                oldest.sort_by_key(|&i| alerts[i].told_at);
                oldest.truncate(count);
                let mut i = 0;
                alerts.retain(|_| {
                    i += 1;
                    !oldest.contains(&(i - 1))
                });
            });
        }
        out
    }

    // ---- 仍没解决的情况 ----

    fn told_path(&self) -> PathBuf {
        self.root.join(".told.json")
    }

    /// 说过的里面还没解决的。`standing` 是这次扫描发现的全部；不在其中的已经解决，再发生要重新说。
    /// 这份文件读不了、写不进时只是会重复提示，不值得报错。
    pub fn still_told(&self, standing: &[Warning]) -> BTreeSet<(String, String)> {
        let told = self.told();
        let mut left = told.clone();
        left.retain(|(path, message)| standing.iter().any(|w| (&w.path, &w.message) == (path, message)));
        if left.len() < told.len() {
            self.write_told(&left);
        }
        left
    }

    fn told(&self) -> BTreeSet<(String, String)> {
        fsx::read_json::<ToldFile>(&self.told_path()).ok().flatten().unwrap_or_default().told
    }

    /// 记下已经说过这些，返回其中之前没说过的。调用方要持有锁。
    pub fn tell(&self, warnings: Vec<Warning>) -> Vec<Warning> {
        let mut told = self.told();
        let count = told.len();
        let fresh: Vec<Warning> =
            warnings.into_iter().filter(|w| told.insert((w.path.clone(), w.message.clone()))).collect();
        if told.len() > count {
            self.write_told(&told);
        }
        fresh
    }

    fn write_told(&self, told: &BTreeSet<(String, String)>) {
        let path = self.told_path();
        // 更新版本写的不能动。
        if matches!(fsx::read_json::<ToldFile>(&path), Err(e) if !matches!(e, Error::Corrupt(_))) {
            return;
        }
        let _ = if told.is_empty() {
            fs::remove_file(&path).at("清除", &path)
        } else {
            fsx::write_json(&self.tmp(), &path, &ToldFile { format: FORMAT, told: told.clone() })
        };
    }

    /// 用户看过了，从磁盘上去掉。调用方要持有锁。
    pub fn drop_alerts(&self, seen: impl Fn(&Alert) -> bool) -> Result<()> {
        for name in self.alert_files() {
            // 读不了的文件里没有用户能看到的提示，不用动。
            let read = fsx::read_json::<AlertFile>(&self.root.join(&name));
            if read.is_ok_and(|file| file.unwrap_or_default().alerts.iter().any(&seen)) {
                self.update_alerts(&name, |alerts| alerts.retain(|a| !seen(a)))?;
            }
        }
        Ok(())
    }

    fn update_alerts(&self, name: &str, change: impl FnOnce(&mut Vec<Alert>)) -> Result<()> {
        let path = self.root.join(name);
        let mut alerts = match fsx::read_json::<AlertFile>(&path) {
            // 提示文件本身坏了：留给人看，不能因此挡住所有命令。
            Err(Error::Corrupt(message)) => {
                let aside = fsx::aside_name(&path);
                fs::rename(&path, &aside).at("改名", &path)?;
                vec![Alert::new("", format!("{message}。已另存为 {}，里面可能有没看到的提示", aside.display()))]
            }
            other => other?.unwrap_or_default().alerts,
        };
        change(&mut alerts);
        if alerts.is_empty() {
            return match fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e).at("清除", &path),
                _ => Ok(()),
            };
        }
        fsx::write_json(&self.tmp(), &path, &AlertFile { format: FORMAT, alerts })
    }

    /// 逐条改写还留着的提示。读不了的由 check_alert_files 说明。
    pub fn rewrite_alerts(&self, change: impl Fn(&mut Alert)) -> Result<()> {
        for name in self.alert_files() {
            if fsx::read_json::<AlertFile>(&self.root.join(&name)).is_ok() {
                self.update_alerts(&name, |alerts| alerts.iter_mut().for_each(&change))?;
            }
        }
        Ok(())
    }

    /// 独占整个存放路径。进程退出或被杀时由系统释放。
    pub fn lock(&self) -> Result<File> {
        let path = self.root.join(".lock");
        // 不跟随符号链接，否则会在别处建出文件。
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false).custom_flags(OFlags::NOFOLLOW.bits() as i32);
        let file = options.open(&path).at("打开锁文件", &path)?;
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => {
                    // 等锁的时候可能刚好换了存放路径，不能再往旧目录里写。
                    check_moved(&self.root)?;
                    return Ok(file);
                }
                Err(TryLockError::Error(e)) => return Err(e).at("锁定", &path),
                Err(TryLockError::WouldBlock) if start.elapsed() > LOCK_TIMEOUT => {
                    return Err(Error::Busy(
                        "另一个 Satchel 进程占用存放目录超过 30 秒，可能在重建索引或更换存放路径，请稍后重试".into(),
                    ));
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    // ---- 目录与路径 ----

    pub(crate) fn ensure_dir(&self, dir: &Path) -> Result<()> {
        match fs::create_dir(dir) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => check_real_dir(dir),
            other => other.at("新建目录", dir),
        }
    }

    /// 文件的绝对路径。逐级确认上级都是真实目录，不经符号链接跑到存放路径外面。
    pub fn locate(&self, path: &StorePath, create: bool) -> Result<PathBuf> {
        let rel = path.to_string();
        let mut abs = self.root.clone();
        let mut parts = rel.split('/').peekable();
        while let Some(part) = parts.next() {
            abs.push(part);
            if parts.peek().is_some() {
                if create {
                    self.ensure_dir(&abs)?;
                } else {
                    check_real_dir(&abs)?;
                }
            }
        }
        Ok(abs)
    }

    /// 项目目录，没有就新建。
    pub fn project_dir(&self, project: &ProjectName) -> Result<PathBuf> {
        let client = self.root.join(&project.client);
        self.ensure_dir(&client)?;
        let dir = client.join(&project.name);
        self.ensure_dir(&dir)?;
        Ok(dir)
    }

    pub fn meta_path(&self, task_key: &str) -> PathBuf {
        self.root.join(task_key).join(".meta.json")
    }

    /// 任务的 `.meta.json` 读不出来，又不能另存后重建：由更新版本写入、没有权限、不是普通文件，
    /// 或者损坏了而目录不可写。这时整个任务都不能动，返回原因。
    pub fn sealed_by(&self, task_key: &str, error: &Error) -> Option<String> {
        match error {
            Error::Corrupt(_) if self.writable(task_key) => None,
            Error::Corrupt(message) => Some(format!("{message}，任务目录又不可写，没法另存后重建")),
            other => Some(other.to_string()),
        }
    }

    /// 能不能更新这个任务的 `.meta.json`。
    pub fn writable(&self, task_key: &str) -> bool {
        use rustix::fs::Access;
        rustix::fs::access(self.root.join(task_key), Access::WRITE_OK | Access::EXEC_OK).is_ok()
    }

    pub fn sealed(&self, task_key: &str) -> Option<String> {
        let error = fsx::read_json::<TaskMeta>(&self.meta_path(task_key)).err()?;
        self.sealed_by(task_key, &error)
    }

    // ---- 基线与旧版本 ----

    pub fn object_path(&self, hash: &str) -> PathBuf {
        self.root.join(".versions/objects").join(&hash[..2]).join(hash)
    }

    /// 前缀目录被换成符号链接时按没有处理：外面的文件不可信，当成已有就会少留一份内容。
    pub fn has_object(&self, hash: &str, size: u64) -> bool {
        if !fsx::valid_hash(hash) {
            return false;
        }
        let path = self.object_path(hash);
        path.parent().is_some_and(fsx::is_real_dir)
            && fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == size)
    }

    /// 留一份内容。必须是独立的副本：硬链接会随外部软件的原地改写一起变。
    pub fn keep_object(&self, staged: &Staged) -> Result<()> {
        if self.has_object(&staged.hash, staged.size) {
            return Ok(());
        }
        let copy = self.tmp().join(fsx::new_id());
        let result = (|| {
            fs::copy(&staged.path, &copy).at("保存基线", &copy)?;
            File::open(&copy).and_then(|f| f.sync_data()).at("保存基线", &copy)?;
            fs::set_permissions(&copy, Permissions::from_mode(0o444)).at("保存基线", &copy)?;
            let dest = self.object_path(&staged.hash);
            self.ensure_dir(dest.parent().expect("对象路径总有上级"))?;
            fs::rename(&copy, &dest).at("保存基线", &dest)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&copy);
        }
        result
    }

    /// 把一份保存过的内容取到暂存区，并核对哈希。
    pub fn stage_object(&self, hash: &str) -> Result<Staged> {
        if !fsx::valid_hash(hash) {
            return Err(Error::Corrupt("版本记录里的哈希不正确".into()));
        }
        let path = self.object_path(hash);
        check_real_dir(path.parent().expect("对象路径总有上级"))?;
        let staged = fsx::stage(&self.tmp(), &mut fsx::open_plain(&path).at("读取旧版本", &path)?)?;
        if staged.hash != hash {
            return Err(Error::Corrupt(format!("旧版本 {} 已损坏，没有恢复", path.display())));
        }
        Ok(staged)
    }

    pub fn history_path(&self, id: &str) -> PathBuf {
        self.root.join(".versions/files").join(format!("{id}.json"))
    }

    pub fn history(&self, id: &str) -> Result<Vec<VersionRecord>> {
        Ok(fsx::read_json::<History>(&self.history_path(id))?.map(|h| h.versions).unwrap_or_default())
    }

    /// 把 `old` 描述的内容记为旧版本，返回版本号。没有留下内容的（日志、大文件）返回 `None`。
    pub fn add_version(&self, file: &StorePath, old: &Entry, replaced_at: Timestamp) -> Result<Option<u32>> {
        if !keeps_versions(file.name(), old.size) || !self.has_object(&old.hash, old.size) {
            return Ok(None);
        }
        let path = self.history_path(&old.id);
        let mut versions = match self.history(&old.id) {
            Err(Error::Corrupt(message)) => {
                let aside = fsx::aside_name(&path);
                self.add_alerts(&[Alert::new(
                    file.to_string(),
                    format!(
                        "版本记录损坏：{message}。已另存为 {}，之前的旧版本列不出来了，内容仍在 .versions/objects",
                        aside.display()
                    ),
                )])?;
                fs::rename(&path, &aside).at("改名", &path)?;
                Vec::new()
            }
            other => other?,
        };
        // 上次写完记录、没来得及写 .meta.json 就中断时，会再来一次。
        if let Some(last) = versions.last()
            && last.hash == old.hash
            && last.written_at == old.changed_at
        {
            return Ok(Some(last.n));
        }
        let n = versions.last().map_or(1, |v| v.n + 1);
        versions.push(VersionRecord {
            n,
            hash: old.hash.clone(),
            size: old.size,
            written_at: old.changed_at,
            written_by: old.changed_by.clone(),
            replaced_at,
        });
        fsx::write_json(&self.tmp(), &path, &History { format: FORMAT, versions })?;
        Ok(Some(n))
    }

    // ---- 回收站 ----

    /// 返回全部条目，以及读不出来的条目。
    pub fn trash(&self) -> Result<(Vec<TrashItem>, Vec<BrokenTrash>)> {
        let dir = self.root.join(".trash");
        let (mut items, mut broken) = (Vec::new(), Vec::new());
        for found in fs::read_dir(&dir).at("读取回收站", &dir)? {
            let entry_dir = found.at("读取回收站", &dir)?.path();
            let Some(id) = entry_dir.file_name().and_then(|n| n.to_str()).filter(|n| fsx::valid_id(n)) else {
                continue;
            };
            // 目录被换成符号链接时不能跟着走，否则恢复会移动存放路径外的文件。
            if [&entry_dir, &entry_dir.join("file")].iter().any(|p| p.is_symlink()) {
                broken.push(BrokenTrash { id: id.to_owned(), project: None, dir: entry_dir });
                continue;
            }
            let record = match fsx::read_json::<TrashRecord>(&entry_dir.join("entry.json")) {
                Ok(Some(record)) if fsx::valid_id(&record.entry.id) => record,
                // 新建条目时中断，既没有记录也没有内容。
                Ok(None) if self.trash_is_empty(id) && fs::remove_dir(&entry_dir).is_ok() => continue,
                _ => {
                    broken.push(BrokenTrash { id: id.to_owned(), project: guess_project(&entry_dir), dir: entry_dir });
                    continue;
                }
            };
            let Some(path) = StorePath::parse(&record.path) else {
                broken.push(BrokenTrash { id: id.to_owned(), project: None, dir: entry_dir });
                continue;
            };
            let content = entry_dir.join("file").join(path.name());
            let present = fs::symlink_metadata(&content).is_ok_and(|m| m.is_file());
            items.push(TrashItem { id: id.to_owned(), record, path, content, present });
        }
        items.sort_by(|a, b| b.record.deleted_at.cmp(&a.record.deleted_at).then_with(|| a.id.cmp(&b.id)));
        Ok((items, broken))
    }

    /// 换名恢复之前先记下去向。
    pub fn mark_restoring(&self, item: &TrashItem, to: &StorePath) -> Result<()> {
        let record = TrashRecord { restoring_to: Some(to.to_string()), ..item.record.clone() };
        fsx::write_json(&self.tmp(), &self.root.join(".trash").join(&item.id).join("entry.json"), &record)
    }

    /// 先写记录再移入文件，中断在任何一步都能看出文件在哪。
    pub fn trash_file(&self, file: &Path, id: &str, record: &TrashRecord, name: &str) -> Result<()> {
        let content = self.new_trash_dir(id, name)?;
        let dir = self.root.join(".trash").join(id);
        let moved = fsx::write_json(&self.tmp(), &dir.join("entry.json"), record)
            .inspect(|()| fsx::checkpoint("trash-recorded"))
            .and_then(|()| fs::rename(file, &content).at("移入回收站", file));
        if let Err(e) = moved {
            self.remove_trash_dir(id);
            return Err(e);
        }
        Ok(())
    }

    /// 条目不存在，或里面没有内容。靠删空目录来判断：只要有任何东西就删不掉，也就不算空。
    pub fn trash_is_empty(&self, id: &str) -> bool {
        let dir = self.root.join(".trash").join(id);
        let gone = |e: io::Error| e.kind() == io::ErrorKind::NotFound;
        match fs::symlink_metadata(&dir) {
            Ok(m) => m.is_dir() && fs::remove_dir(dir.join("file")).map_or_else(gone, |()| true),
            Err(e) => gone(e),
        }
    }

    /// 文件已经被外部删除，用基线补一份。
    pub fn trash_object(&self, record: &TrashRecord, name: &str) -> Result<()> {
        let staged = self.stage_object(&record.entry.hash)?;
        let id = fsx::new_id();
        let content = self.new_trash_dir(&id, name)?;
        fs::rename(&staged.path, &content).at("移入回收站", &content)?;
        staged.placed();
        fsx::write_json(&self.tmp(), &self.root.join(".trash").join(&id).join("entry.json"), record)
    }

    fn new_trash_dir(&self, id: &str, name: &str) -> Result<PathBuf> {
        let files = self.root.join(".trash").join(id).join("file");
        fs::create_dir_all(&files).at("新建目录", &files)?;
        Ok(files.join(name))
    }

    /// 只在内容已移走，或内容另有保存时调用。
    pub fn remove_trash_dir(&self, id: &str) {
        let _ = fs::remove_dir_all(self.root.join(".trash").join(id));
    }
}

/// 记录不合格但 JSON 还能读时，尽量认出原来属于哪个项目。
fn guess_project(entry_dir: &Path) -> Option<ProjectName> {
    let mut text = Vec::new();
    io::Read::read_to_end(&mut fsx::open_plain(&entry_dir.join("entry.json")).ok()?, &mut text).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&text).ok()?;
    Some(StorePath::parse(value.get("path")?.as_str()?)?.project)
}

fn check_moved(root: &Path) -> Result<()> {
    match fsx::read_json::<MovedRecord>(&root.join(MOVED))? {
        None => Ok(()),
        Some(moved) => Err(Error::BadRoot(format!(
            "存放目录已经换到 {}，{} 是换下来的旧目录。请重试一次；还是这样，就请用户检查配置文件里的 root。\
             确实要改回旧目录的，删掉里面的 {MOVED}",
            shown(&moved.to),
            shown(root)
        ))),
    }
}

fn check_real_dir(dir: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(dir).at("读取目录", dir)?;
    let shown = printable(&dir.display().to_string());
    if meta.is_symlink() {
        return Err(Error::Invalid(format!("{shown} 是符号链接，可能指向存放路径之外，已拒绝")));
    }
    if !meta.is_dir() {
        return Err(Error::Exists(format!("{shown} 已存在且不是目录")));
    }
    Ok(())
}

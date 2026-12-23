//! 让记录与磁盘一致。每次操作前都会运行一遍，外部软件的改动、改名、删除和新文件都在这里收进来。
//!
//! 写入顺序固定为：内容副本 → 版本记录与回收站 → 一次性事件 → `.meta.json` → 索引。
//! 在任何一步中断，下次扫描都能从剩下的信息接着做完，重复执行也不会多出版本。

use crate::{
    error::{Error, IoContext, Result},
    fsx::{self, FORMAT, Stat},
    index::{Index, Row},
    layout::{Alert, Entry, Layout, TaskMeta, TrashRecord, keeps_versions},
    names::{StorePath, Usage},
};
use jiff::Timestamp;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs, io,
    path::Path,
    time::Duration,
};

/// 不经 Satchel 的改动记在这个名下。
pub const EXTERNAL: &str = "外部";

#[derive(Debug, Clone)]
pub(crate) struct Node {
    pub path: StorePath,
    pub entry: Entry,
    pub stat: Stat,
    /// 哈希与 `stat` 是否可靠地对应；不可靠时下次扫描重新算。
    pub settled: bool,
}

/// 需要让人知道的情况。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// 相对存放路径的位置，权限过滤靠它。
    pub path: String,
    pub message: String,
    /// 有文件因此看不到或可能丢失。任何命令都要当场提示，不只在查看状态时显示。
    pub urgent: bool,
}

impl From<Alert> for Warning {
    fn from(alert: Alert) -> Warning {
        Warning { path: alert.path, message: alert.message, urgent: true }
    }
}

#[derive(Default)]
pub(crate) struct Snapshot {
    pub nodes: BTreeMap<String, Node>,
    /// 目录暂时读不了，里面的文件状态不明；记录原样保留。
    unreadable: BTreeMap<String, Entry>,
    /// 全部任务目录，含空的。
    pub tasks: BTreeSet<String>,
    /// 整个不能动的目录和原因：记录读不出来的任务，或者读不了的客户、项目、任务目录。
    /// 里面的文件不出现在 `nodes` 里，也绝不往里写。
    pub sealed: BTreeMap<String, String>,
    /// 每次扫描都会重新发现的情况。只出现一次的事件另记在 [`Alert`] 里。
    pub warnings: Vec<Warning>,
}

impl Snapshot {
    /// 由内存中的状态重写一个任务的 `.meta.json`。
    pub fn write_meta(&self, layout: &Layout, task_key: &str) -> Result<()> {
        if let Some((_, reason)) = self.sealed(task_key) {
            return Err(Error::Corrupt(format!("任务 {task_key} 暂时不能写入：{reason}")));
        }
        let prefix = format!("{task_key}/");
        let live = self.nodes.iter().map(|(path, node)| (path, &node.entry));
        let files: BTreeMap<String, Entry> = live
            .chain(&self.unreadable)
            .filter_map(|(path, entry)| Some((path.strip_prefix(&prefix)?.to_owned(), entry.clone())))
            .collect();
        let path = layout.meta_path(task_key);
        if files.is_empty() && !path.exists() {
            return Ok(());
        }
        fsx::write_json(&layout.tmp(), &path, &TaskMeta { format: FORMAT, files })
    }

    /// 全部记录，含暂时读不了的文件。
    pub fn all_entries(&self) -> impl Iterator<Item = &Entry> {
        self.nodes.values().map(|n| &n.entry).chain(self.unreadable.values())
    }

    /// `path` 所在的、不能动的目录和原因。
    pub fn sealed(&self, path: &str) -> Option<(&str, &str)> {
        let found = self.sealed.iter().find(|(dir, _)| is_under(path, dir));
        found.map(|(dir, reason)| (dir.as_str(), reason.as_str()))
    }

    fn warn(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.warnings.push(Warning { path: path.into(), message: message.into(), urgent: false });
    }

    fn warn_unreadable(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.warnings.push(Warning { path: path.into(), message: message.into(), urgent: true });
    }
}

struct Walk<'a> {
    layout: &'a Layout,
    rows: &'a HashMap<String, Row>,
    files: BTreeMap<String, (StorePath, Stat)>,
    metas: BTreeMap<String, Entry>,
    /// 读不了的目录。
    blocked: Vec<String>,
    dirty: BTreeSet<String>,
    /// 读不出来的 `.meta.json`：任务和原因。
    damaged: Vec<(String, String)>,
    /// 改写记录之后就不会再发现的事：所在的任务和提示。
    alerts: Vec<(String, Alert)>,
    snap: Snapshot,
}

impl Walk<'_> {
    /// `rel` 的层级：0 存放路径，1 客户，2 项目，3 任务，更深是任务里的子目录。
    fn dir(&mut self, rel: &str, depth: usize) -> Result<()> {
        let abs = self.layout.root.join(rel);
        if depth == 3 {
            self.snap.tasks.insert(rel.to_owned());
        }
        let entries = match fs::read_dir(&abs) {
            // 根目录读不了时整个操作都不能继续。
            Err(e) if depth == 0 => return Err(e).at("读取存放路径", &abs),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.snap.tasks.remove(rel);
                return Ok(());
            }
            Err(e) => {
                self.block_all(rel, depth, &e);
                return Ok(());
            }
            Ok(entries) => entries,
        };
        if depth == 3 && !self.meta(rel) {
            return Ok(());
        }
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    self.block(rel, &e);
                    return Ok(());
                }
            };
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                let lossy = entry.file_name().to_string_lossy().into_owned();
                self.snap.warn(join(rel, &lossy), "文件名不是 UTF-8，没有收录；改名后会自动收录");
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let path = join(rel, &name);
            let meta = match fs::symlink_metadata(self.layout.root.join(&path)) {
                Ok(meta) => meta,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    self.block_all(&path, depth + 1, &e);
                    continue;
                }
            };
            if meta.is_dir() {
                self.dir(&path, depth + 1)?;
            } else if meta.is_symlink() {
                self.snap.warn(path, "是符号链接，没有收录");
            } else if !meta.is_file() {
                self.snap.warn(path, "不是普通文件，没有收录");
            } else if let Some(parsed) = StorePath::parse(&path) {
                self.files.insert(path, (parsed, Stat::from(&meta)));
            } else {
                self.snap.warn(path, "不在任何任务目录里，没有收录；请移到“客户/项目/任务/用途”下");
            }
        }
        Ok(())
    }

    fn block(&mut self, rel: &str, error: &io::Error) {
        self.snap.warn_unreadable(rel, format!("读取失败，里面的文件暂时看不到，记录仍保留：{error}"));
        self.blocked.push(rel.to_owned());
    }

    /// 一点也没读到的目录。读不到任务的记录就不能改写它，所以任务和更上层的整个不能动。
    fn block_all(&mut self, rel: &str, depth: usize, error: &io::Error) {
        self.block(rel, error);
        if depth <= 3 {
            self.snap.sealed.insert(rel.to_owned(), format!("读取失败：{error}"));
        }
    }

    /// 读任务的记录。读不了时整个任务都不能动，返回 `false`。
    fn meta(&mut self, task_key: &str) -> bool {
        let path = self.layout.meta_path(task_key);
        let meta = match fsx::read_json::<TaskMeta>(&path) {
            Err(e) => {
                if let Some(reason) = self.layout.sealed_by(task_key, &e) {
                    // 没有这份记录就不知道哪些是新文件，收录或改写都可能弄丢东西。
                    let message = "这个任务暂时不能用：里面的文件没有显示，也不会改动，修好后自动恢复";
                    self.snap.warn_unreadable(task_key, format!("{message}。原因：{reason}"));
                    self.snap.sealed.insert(task_key.to_owned(), reason);
                    return false;
                }
                self.damaged.push((task_key.to_owned(), e.to_string()));
                self.dirty.insert(task_key.to_owned());
                return true;
            }
            Ok(meta) => meta,
        };
        for (rest, mut entry) in meta.into_iter().flat_map(|m| m.files) {
            let path = format!("{task_key}/{rest}");
            if StorePath::parse(&path).is_none() {
                let alert = Alert::new(task_key, format!("记录里有不合格的位置 {rest:?}，已忽略"));
                self.alerts.push((task_key.to_owned(), alert));
                self.dirty.insert(task_key.to_owned());
                continue;
            }
            if !fsx::valid_id(&entry.id) {
                // 编号用来拼路径，绝不能照用。索引里还有原来的就沿用，旧版本才对得上。
                match self.rows.get(&path) {
                    Some(row) => entry.id = row.entry.id.clone(),
                    None => {
                        entry.id = fsx::new_id();
                        let alert = Alert::new(&path, "记录里的编号不正确，已换新编号，之前的旧版本对不上了");
                        self.alerts.push((task_key.to_owned(), alert));
                    }
                }
                self.dirty.insert(task_key.to_owned());
            }
            // 哈希不合格时照常往下走：与实际内容对不上，会按外部改动重新计算，标签得以保留。
            self.metas.insert(path, entry);
        }
        true
    }
}

/// 相对存放路径的位置：`path` 就是 `dir`，或者在它里面。
pub fn is_under(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn join(rel: &str, name: &str) -> String {
    if rel.is_empty() { name.to_owned() } else { format!("{rel}/{name}") }
}

struct Captured {
    hash: String,
    size: u64,
    stat: Stat,
    settled: bool,
}

/// 算哈希，并保证留有一份基线。
fn capture(layout: &Layout, path: &StorePath) -> Result<Captured> {
    let abs = layout.locate(path, false)?;
    let mut file = fsx::open_plain(&abs).at("读取", &abs)?;
    let stat = Stat::from(&file.metadata().at("读取", &abs)?);
    // 必须在读内容之前判断：之后同一时间刻度内的改动从 stat 上看不出来。
    let settled = stat.settled();
    let (mut hash, mut size) = fsx::hash_copy(&mut file, &mut io::sink()).at("读取", &abs)?;
    if keeps_versions(path.name(), size) && !layout.has_object(&hash, size) {
        let staged = fsx::stage(&layout.tmp(), &mut fsx::open_plain(&abs).at("读取", &abs)?)?;
        layout.keep_object(&staged)?;
        // 两次读取之间又变了的话，以真正留下来的那份为准。
        (hash, size) = (staged.hash.clone(), staged.size);
    }
    Ok(Captured { hash, size, stat, settled })
}

fn mtime(stat: &Stat) -> Timestamp {
    Timestamp::from_nanosecond(stat.mtime_ns.into()).unwrap_or_else(|_| Timestamp::now())
}

pub(crate) fn reconcile(layout: &Layout, index: &Index) -> Result<Snapshot> {
    let rows = index.rows()?;
    let mut walk = Walk {
        layout,
        rows: &rows,
        files: BTreeMap::new(),
        metas: BTreeMap::new(),
        blocked: Vec::new(),
        dirty: BTreeSet::new(),
        damaged: Vec::new(),
        alerts: Vec::new(),
        snap: Snapshot::default(),
    };
    walk.dir("", 0)?;
    let Walk { files, metas, blocked, mut dirty, damaged, alerts: mut found, mut snap, .. } = walk;
    set_damaged_aside(layout, damaged, &files, &rows)?;
    // 不能动的目录里的文件状态不明，索引里的记录原样留着。
    for (path, row) in &rows {
        if snap.sealed(path).is_some() {
            snap.unreadable.insert(path.clone(), row.entry.clone());
        }
    }
    let mut known = merge_known(layout, metas, &rows, &files, &snap.unreadable, &mut dirty);

    // 目录暂时读不了，不等于文件被删了。
    let is_blocked = |path: &str| blocked.iter().any(|b| is_under(path, b));
    let hidden: Vec<String> = known.keys().filter(|p| !files.contains_key(*p) && is_blocked(p)).cloned().collect();
    for path in hidden {
        if let Some(entry) = known.remove(&path) {
            snap.unreadable.insert(path, entry);
        }
    }

    let mut fresh = Vec::new();
    for (key, (path, stat)) in files {
        let Some(mut entry) = known.remove(&key) else {
            fresh.push((key, path));
            continue;
        };
        let unchanged = rows.get(&key).is_some_and(|r| r.stat == Some(stat) && r.entry.hash == entry.hash);
        let (mut stat, mut settled) = (stat, true);
        if !unchanged {
            match capture(layout, &path) {
                Ok(now) => {
                    if now.hash != entry.hash {
                        supersede(layout, &path, &mut entry, &now)?;
                        dirty.insert(path.task_key());
                    }
                    (stat, settled) = (now.stat, now.settled);
                }
                Err(Error::Io { source, .. }) => {
                    snap.warn_unreadable(&key, format!("读取失败，暂时看不到，记录仍保留：{source}"));
                    snap.unreadable.insert(key, entry);
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        snap.nodes.insert(key, Node { path, entry, stat, settled });
    }

    let live = snap.nodes.values().map(|n| &n.entry);
    let mut alive: HashSet<String> = live.chain(snap.unreadable.values()).map(|e| e.id.clone()).collect();

    // 剩下的 known 是记录里有、磁盘上没有的；fresh 正相反。先把两边能对上的认作改名。
    let mut missing = known;
    let mut reclaimed = Vec::new();
    let mut trash = Vec::new();
    if !missing.is_empty() || !fresh.is_empty() {
        // 读不出来的条目由查看回收站、状态的命令提示。
        trash = layout.trash()?.0;
    }
    for (key, path) in fresh {
        let now = match capture(layout, &path) {
            Ok(now) => now,
            Err(Error::Io { source, .. }) => {
                snap.warn_unreadable(key, format!("读取失败，暂未收录：{source}"));
                continue;
            }
            Err(e) => return Err(e),
        };
        let mut entry = if let Some(from) = renamed_from(&missing, &path, &now) {
            let entry = missing.remove(&from).expect("刚从这里找到");
            dirty.insert(StorePath::parse(&from).expect("读入时检查过").task_key());
            entry
        } else if let Some(item) = trash.iter().find(|t| {
            // 外部删掉后又放回来，或从回收站恢复到一半被中断。
            let returned = t.record.path == key && (t.record.external || !t.present);
            let renamed = t.record.restoring_to.as_ref() == Some(&key) && !t.present;
            (returned || renamed) && !reclaimed.contains(&t.id)
        }) {
            reclaimed.push(item.id.clone());
            item.record.entry.clone()
        } else {
            Entry {
                id: fsx::new_id(),
                tags: Vec::new(),
                source: EXTERNAL.into(),
                added_at: Timestamp::now(),
                changed_at: mtime(&now.stat),
                changed_by: EXTERNAL.into(),
                hash: now.hash.clone(),
                size: now.size,
            }
        };
        if alive.contains(&entry.id) {
            entry.id = fsx::new_id();
        }
        alive.insert(entry.id.clone());
        if entry.hash != now.hash {
            supersede(layout, &path, &mut entry, &now)?;
        }
        dirty.insert(path.task_key());
        snap.nodes.insert(key, Node { path, entry, stat: now.stat, settled: now.settled });
    }

    let mut alerts = Vec::new();
    for (key, entry) in missing {
        let path = StorePath::parse(&key).expect("读入时检查过");
        dirty.insert(path.task_key());
        // 改名或删除做到一半被中断：文件已经在新位置或回收站里。
        if alive.contains(&entry.id) || trash.iter().any(|t| t.present && t.record.entry.id == entry.id) {
            continue;
        }
        if keeps_versions(path.name(), entry.size) && layout.has_object(&entry.hash, entry.size) {
            let record = TrashRecord {
                format: FORMAT,
                path: key.clone(),
                entry,
                deleted_at: Timestamp::now(),
                deleted_by: EXTERNAL.into(),
                external: true,
                restoring_to: None,
            };
            match layout.trash_object(&record, path.name()) {
                Ok(()) => alerts.push(Alert::new(key, "已被外部删除，内容放进了回收站")),
                Err(e) => {
                    let message = format!("已被外部删除，且无法补存到回收站：{e}");
                    found.push((path.task_key(), Alert::new(key, message)));
                }
            }
        } else {
            let message = "已被外部删除，没有留底（日志、大文件或基线缺失），无法恢复";
            found.push((path.task_key(), Alert::new(key, message)));
        }
    }
    for (task_key, alert) in found {
        // 记录改不了的任务，每次扫描都会重新发现同一件事，不能每次都当成新的。
        if snap.tasks.contains(&task_key) && !layout.writable(&task_key) {
            snap.warn_unreadable(alert.path, alert.message);
        } else {
            alerts.push(alert);
        }
    }
    layout.add_alerts(&alerts)?;

    let mut unsaved = Vec::new();
    for task_key in &dirty {
        // 整个任务目录都没了，就没有地方也没有必要写。
        if !snap.tasks.contains(task_key) || snap.sealed(task_key).is_some() {
            continue;
        }
        match snap.write_meta(layout, task_key) {
            // 多半是这个任务的目录不可写，不该挡住其他任务。索引里有一份，下次再写。
            Err(e @ Error::Io { .. }) => unsaved.push((task_key, e)),
            other => other?,
        }
    }
    let all_saved = unsaved.is_empty();
    for (task_key, e) in unsaved {
        snap.warn_unreadable(task_key, format!("标签、来源等记录没能写进 .meta.json，之后会再试：{e}"));
    }
    sync_index(layout, index, &snap, &rows)?;
    for id in reclaimed.iter().filter(|_| all_saved) {
        layout.remove_trash_dir(id);
    }
    // 删除刚写完记录就中断，文件其实还在原处。
    for item in trash.iter().filter(|t| !t.present && alive.contains(&t.record.entry.id)) {
        layout.remove_trash_dir(&item.id);
    }
    drop_empty_tasks(layout, &mut snap);
    Ok(snap)
}

/// 空了这么久的任务才在扫描时去掉。有的软件保存时先删除再新建，这中间删了目录，它就写不进去了。
const EMPTY_FOR: Duration = Duration::from_secs(60);

fn drop_empty_tasks(layout: &Layout, snap: &mut Snapshot) {
    let used: HashSet<String> = snap.nodes.values().map(|n| n.path.task_key()).collect();
    let empty: Vec<String> = snap.tasks.iter().filter(|t| !used.contains(*t)).cloned().collect();
    for task in empty {
        drop_empty_task(layout, snap, &task, EMPTY_FOR);
    }
}

/// 文件都移走或删除之后，空任务随之去掉；再存入或恢复时会重新建。
///
/// 只动存过文件的（有 `.meta.json`），用户自己新建的空目录留着；里面还有任何别的东西也不动。
pub(crate) fn drop_empty_task(layout: &Layout, snap: &mut Snapshot, task: &str, quiet: Duration) {
    // 记录里还有的，或者换到一半、可能还要把内容放回来的，都不动。
    let busy = || fs::read_dir(layout.swap()).map_or(true, |mut entries| entries.next().is_some());
    let meta = layout.meta_path(task);
    let ours = || matches!(fsx::read_json::<TaskMeta>(&meta), Ok(Some(meta)) if meta.files.is_empty());
    let Some(dir) = meta.parent() else { return };
    if snap.sealed(task).is_some() || !ours() || busy() || !only_empty_usages(dir, quiet) {
        return;
    }
    // 都只删空目录：这时刚好有文件放进来，就删不掉，正好留着。
    for usage in Usage::ALL {
        let _ = fs::remove_dir(dir.join(usage.as_str()));
    }
    if only_empty_usages(dir, Duration::ZERO) && fs::remove_file(&meta).is_ok() && fs::remove_dir(dir).is_ok() {
        snap.tasks.remove(task);
    }
}

/// 除了 `.meta.json`，只有空的用途目录，而且这么久没有动过。
fn only_empty_usages(dir: &Path, quiet: Duration) -> bool {
    let still = |path: &Path| {
        let changed = fs::symlink_metadata(path).and_then(|m| m.modified());
        quiet.is_zero() || changed.is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= quiet))
    };
    let empty = |path: &Path| fsx::is_real_dir(path) && fs::read_dir(path).is_ok_and(|mut e| e.next().is_none());
    let Ok(mut entries) = fs::read_dir(dir) else { return false };
    still(dir)
        && entries.all(|entry| {
            entry.is_ok_and(|entry| {
                let (name, path) = (entry.file_name(), entry.path());
                name == ".meta.json" || (Usage::ALL.iter().any(|u| name == u.as_str()) && empty(&path) && still(&path))
            })
        })
}

/// 损坏的 `.meta.json` 改名留存，并说清楚有没有丢东西。
fn set_damaged_aside(
    layout: &Layout,
    damaged: Vec<(String, String)>,
    files: &BTreeMap<String, (StorePath, Stat)>,
    rows: &HashMap<String, Row>,
) -> Result<()> {
    for (task_key, reason) in damaged {
        let lost = files.iter().filter(|(key, (path, _))| path.task_key() == task_key && !rows.contains_key(*key));
        let outcome = match lost.count() {
            0 => "里面的标签和来源已从索引恢复".to_owned(),
            n => format!("有 {n} 个文件在索引里也没有记录，它们的标签、来源和旧版本对应关系丢失了，可到另存的文件里找"),
        };
        let path = layout.meta_path(&task_key);
        let aside = fsx::aside_name(&path);
        layout.add_alerts(&[Alert::new(task_key, format!("{reason}。已另存为 {}；{outcome}", aside.display()))])?;
        fs::rename(&path, &aside).at("改名", &path)?;
    }
    Ok(())
}

/// 合并 `.meta.json` 与索引里的记录，并保证编号不重复。`.meta.json` 优先；
/// 索引只补 `.meta.json` 丢失的部分（例如整个任务目录被删或文件损坏）。
///
/// `untouched` 是不能动的任务里的文件，不参与合并，但它们的编号不能让别处占用。
fn merge_known(
    layout: &Layout,
    metas: BTreeMap<String, Entry>,
    rows: &HashMap<String, Row>,
    files: &BTreeMap<String, (StorePath, Stat)>,
    untouched: &BTreeMap<String, Entry>,
    dirty: &mut BTreeSet<String>,
) -> BTreeMap<String, Entry> {
    // 文件已经不在那里的，是移动做到一半，编号归新位置。
    let in_place = |path: &str| fs::symlink_metadata(layout.root.join(path)).is_ok();
    let taken: HashSet<&str> =
        untouched.iter().filter(|(path, _)| in_place(path)).map(|(_, entry)| entry.id.as_str()).collect();
    let mut by_id: HashMap<&str, Vec<&String>> = HashMap::new();
    for (path, entry) in &metas {
        by_id.entry(&entry.id).or_default().push(path);
    }
    // 编号重复：用户复制了整个任务目录，或移动做到一半。原来那份保留编号，其余换新的。
    let mut losers = HashSet::new();
    for (id, paths) in &by_id {
        if taken.contains(id) {
            losers.extend(paths.iter().map(|p| (*p).clone()));
            continue;
        }
        let rank =
            |p: &&&String| (!files.contains_key(**p), rows.get(**p).is_none_or(|r| r.entry.id != *id), (**p).clone());
        let keeper = paths.iter().min_by_key(rank).expect("至少一个");
        losers.extend(paths.iter().filter(|p| *p != keeper).map(|p| (*p).clone()));
    }
    let ids: HashSet<String> = by_id.keys().map(|id| id.to_string()).collect();
    let mut known = BTreeMap::new();
    for (path, mut entry) in metas {
        if losers.contains(&path) {
            dirty.insert(StorePath::parse(&path).expect("读入时检查过").task_key());
            if !files.contains_key(&path) {
                continue;
            }
            entry.id = fsx::new_id();
        }
        known.insert(path, entry);
    }
    for (path, row) in rows {
        if ids.contains(&row.entry.id) || known.contains_key(path) || untouched.contains_key(path) {
            continue;
        }
        if let Some(parsed) = StorePath::parse(path) {
            dirty.insert(parsed.task_key());
            known.insert(path.clone(), row.entry.clone());
        }
    }
    known
}

/// 内容相同才算改名。空文件内容都一样，还要求文件名相同。
fn renamed_from(missing: &BTreeMap<String, Entry>, path: &StorePath, now: &Captured) -> Option<String> {
    missing
        .iter()
        .filter(|(_, entry)| entry.hash == now.hash)
        .filter_map(|(key, _)| Some((key, StorePath::parse(key)?)))
        .filter(|(_, old)| now.size > 0 || old.name() == path.name())
        .min_by_key(|(_, old)| (old.name() != path.name(), old.task_key() != path.task_key()))
        .map(|(key, _)| key.clone())
}

fn supersede(layout: &Layout, path: &StorePath, entry: &mut Entry, now: &Captured) -> Result<()> {
    layout.add_version(path, entry, Timestamp::now())?;
    entry.hash = now.hash.clone();
    entry.size = now.size;
    entry.changed_at = mtime(&now.stat);
    entry.changed_by = EXTERNAL.into();
    Ok(())
}

fn sync_index(layout: &Layout, index: &Index, snap: &Snapshot, rows: &HashMap<String, Row>) -> Result<()> {
    let gone: Vec<&String> =
        rows.keys().filter(|p| !snap.nodes.contains_key(*p) && !snap.unreadable.contains_key(*p)).collect();
    let stale: Vec<(&String, &Node)> = snap
        .nodes
        .iter()
        .filter(|(path, node)| !rows.get(*path).is_some_and(|r| r.stat == Some(node.stat) && r.entry == node.entry))
        .collect();
    if !gone.is_empty() {
        index.begin()?;
        for path in gone {
            index.remove(path)?;
        }
        index.commit()?;
    }
    // 分批提交：首次建索引可能要几十秒，中途被打断时下次能接着做。
    for batch in stale.chunks(200) {
        index.begin()?;
        for (path, node) in batch {
            index.put(node, &layout.root.join(path))?;
        }
        index.commit()?;
    }
    Ok(())
}

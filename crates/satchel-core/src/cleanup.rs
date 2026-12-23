//! 永久删除：清理旧版本、清空回收站。只有界面能用。
//!
//! 一份内容可能同时是几个文件的基线或旧版本，所以删之前要把所有记录看一遍，还有任何一处写着它的哈希就留下。
//! 顺序是先删内容、最后改记录：中途被打断时记录还在，再执行一次就能接着删完，不会留下没人认得的内容。

use crate::{
    error::{Error, IoContext, Result},
    fsx,
    layout::{History, Layout, TrashItem, VersionRecord},
    names::shown,
};
use jiff::{SignedDuration, Timestamp};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs, io,
    io::Read as _,
    path::{Path, PathBuf},
};

/// 每个文件最近的这么多个旧版本始终保留。
pub const KEEP_VERSIONS: usize = 10;
/// 被替换不到这么多天的旧版本也保留。
pub const KEEP_DAYS: i64 = 90;

/// 清理旧版本之前给用户看的数字。确认后原样交回来，情况变了就不执行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleanup {
    /// 要删的旧版本数，分属多少个文件，能释放多少字节。
    pub versions: usize,
    pub files: usize,
    pub freed: u64,
    /// 旧版本现在一共占多少，不含当前内容的备份。
    pub used: u64,
    /// 按这个时间算“90 天内”，确认时用的是同一个。
    at: Timestamp,
    /// 每个文件要删的版本号。
    plan: BTreeMap<String, Vec<u32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Purged {
    pub files: usize,
    pub freed: u64,
}

fn expired(versions: &[VersionRecord], at: Timestamp) -> impl Iterator<Item = &VersionRecord> {
    let limit = at.checked_sub(SignedDuration::from_hours(KEEP_DAYS * 24)).unwrap_or(Timestamp::MIN);
    let older = versions.len().saturating_sub(KEEP_VERSIONS);
    versions[..older].iter().filter(move |v| v.replaced_at < limit)
}

/// 算出要删什么。`live` 是现有文件的编号，只清理它们的旧版本；`current` 是现有内容的哈希，
/// 其中可能有还没写进 `.meta.json` 的。
pub(crate) fn plan(
    layout: &Layout,
    live: &BTreeSet<String>,
    current: &HashSet<String>,
    at: Timestamp,
) -> Result<(Cleanup, Vec<(String, u64)>)> {
    let mut plan = BTreeMap::new();
    let mut dropped: HashMap<String, u64> = HashMap::new();
    let mut kept = current.clone();
    let mut used: HashMap<String, u64> = HashMap::new();
    for (id, path) in histories(layout)? {
        // 读不出来的不动，里面提到的内容由下面的 mentioned 留住。
        let Ok(Some(history)) = fsx::read_json::<History>(&path) else { continue };
        used.extend(history.versions.iter().map(|v| (v.hash.clone(), v.size)));
        if !live.contains(&id) {
            continue;
        }
        let drop: Vec<&VersionRecord> = expired(&history.versions, at).collect();
        if drop.is_empty() {
            continue;
        }
        let numbers: Vec<u32> = drop.iter().map(|v| v.n).collect();
        dropped.extend(drop.iter().map(|v| (v.hash.clone(), v.size)));
        kept.extend(history.versions.iter().filter(|v| !numbers.contains(&v.n)).map(|v| v.hash.clone()));
        plan.insert(id, numbers);
    }
    let skip: HashSet<PathBuf> = plan.keys().map(|id| layout.history_path(id)).collect();
    if !plan.is_empty() {
        kept.extend(mentioned(layout, &skip)?);
    }
    let gone: Vec<(String, u64)> = dropped.into_iter().filter(|(hash, _)| !kept.contains(hash)).collect();
    let cleanup = Cleanup {
        versions: plan.values().map(Vec::len).sum(),
        files: plan.len(),
        freed: gone.iter().filter(|(hash, size)| layout.has_object(hash, *size)).map(|(_, size)| size).sum(),
        used: used
            .iter()
            .filter(|(hash, size)| !current.contains(*hash) && layout.has_object(hash, **size))
            .map(|(_, size)| size)
            .sum(),
        at,
        plan,
    };
    Ok((cleanup, gone))
}

impl Cleanup {
    pub(crate) fn at(&self) -> Timestamp {
        self.at
    }

    /// 要删的内容和版本是不是同一批。占用总数不影响删什么，不比较。
    pub(crate) fn same_plan(&self, other: &Cleanup) -> bool {
        (&self.plan, self.freed) == (&other.plan, other.freed)
    }

    pub(crate) fn run(&self, layout: &Layout, gone: &[(String, u64)]) -> Result<()> {
        remove_objects(layout, gone)?;
        fsx::checkpoint("objects-removed");
        for (id, numbers) in &self.plan {
            let path = layout.history_path(id);
            let Some(mut history) = fsx::read_json::<History>(&path)? else { continue };
            history.versions.retain(|v| !numbers.contains(&v.n));
            fsx::write_json(&layout.tmp(), &path, &history)?;
        }
        Ok(())
    }
}

/// 永久删除这些回收站条目，连同它们的旧版本。`alive` 是还在用的编号，它们的旧版本不能动；
/// `current` 是现有内容的哈希。
pub(crate) fn purge(
    layout: &Layout,
    items: &[&TrashItem],
    alive: &HashSet<String>,
    current: &HashSet<String>,
) -> Result<Purged> {
    let trash = layout.root.join(".trash");
    let mut skip: HashSet<PathBuf> = items.iter().map(|t| trash.join(&t.id).join("entry.json")).collect();
    let mut candidates: HashMap<String, u64> = HashMap::new();
    let mut histories = Vec::new();
    for item in items {
        let entry = &item.record.entry;
        candidates.insert(entry.hash.clone(), entry.size);
        if !alive.contains(&entry.id) {
            let path = layout.history_path(&entry.id);
            // 读不出来的留着，不影响删除条目本身。
            if let Ok(Some(history)) = fsx::read_json::<History>(&path) {
                candidates.extend(history.versions.into_iter().map(|v| (v.hash, v.size)));
                skip.insert(path.clone());
                histories.push(path);
            }
        }
    }
    let kept = mentioned(layout, &skip)?;
    let gone: Vec<(String, u64)> =
        candidates.into_iter().filter(|(hash, _)| !kept.contains(hash) && !current.contains(hash)).collect();
    let mut freed = remove_objects(layout, &gone)?;
    fsx::checkpoint("objects-removed");
    for path in histories {
        gone_or(fs::remove_file(&path)).at("删除", &path)?;
    }
    for item in items {
        let size = fs::symlink_metadata(&item.content).map_or(0, |m| m.len());
        let dir = trash.join(&item.id);
        gone_or(fs::remove_dir_all(&dir)).at("删除", &dir)?;
        freed += size;
    }
    Ok(Purged { files: items.len(), freed })
}

fn gone_or(result: io::Result<()>) -> io::Result<()> {
    result.or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
}

fn remove_objects(layout: &Layout, gone: &[(String, u64)]) -> Result<u64> {
    let mut freed = 0;
    for (hash, size) in gone {
        // 顺带挡住不合格的哈希和被换成符号链接的目录。
        if layout.has_object(hash, *size) {
            let path = layout.object_path(hash);
            fs::remove_file(&path).at("删除", &path)?;
            freed += size;
        }
    }
    Ok(freed)
}

/// 编号和版本记录的位置。
fn histories(layout: &Layout) -> Result<Vec<(String, PathBuf)>> {
    let dir = layout.root.join(".versions/files");
    Ok(children(&dir)?
        .into_iter()
        .filter_map(|path| {
            let id = path.file_name()?.to_str()?.strip_suffix(".json")?;
            fsx::valid_id(id).then(|| (id.to_owned(), path.clone()))
        })
        .collect())
}

/// 除 `skip` 以外，所有记录里写着的哈希。
///
/// 直接在原文里找，不解析：损坏后另存的、由更新版本写入的记录，里面提到的内容也不能删。
/// 有一份读不了，就不知道它需要什么，只能什么都不删。
fn mentioned(layout: &Layout, skip: &HashSet<PathBuf>) -> Result<HashSet<String>> {
    let mut records = children(&layout.root.join(".versions/files"))?;
    for entry in children(&layout.root.join(".trash"))?.into_iter().chain(children(&layout.swap())?) {
        if fsx::is_real_dir(&entry) {
            records.extend(children(&entry)?.into_iter().filter(|p| !fsx::is_real_dir(p) && is_json(p)));
        }
    }
    let real =
        |dirs: Vec<PathBuf>| dirs.into_iter().filter(|p| fsx::is_real_dir(p) && !starts(p, ".")).collect::<Vec<_>>();
    for client in real(children(&layout.root)?) {
        for project in real(children(&client)?) {
            for task in real(children(&project)?) {
                records.extend(children(&task)?.into_iter().filter(|p| starts(p, ".meta.json")));
            }
        }
    }
    let mut found = HashSet::new();
    let mut bytes = Vec::new();
    for path in records.iter().filter(|p| !skip.contains(*p)) {
        bytes.clear();
        fsx::open_plain(path).and_then(|mut f| f.read_to_end(&mut bytes)).map_err(|e| unsure(path, &e))?;
        let words = bytes.split(|b| !b.is_ascii_alphanumeric());
        found.extend(
            words.filter_map(|w| std::str::from_utf8(w).ok()).filter(|w| fsx::valid_hash(w)).map(str::to_owned),
        );
    }
    Ok(found)
}

fn unsure(path: &Path, why: &io::Error) -> Error {
    Error::Corrupt(format!("{} 读不了，不能确定哪些内容还要用，所以什么都没有删：{why}", shown(path)))
}

fn children(dir: &Path) -> Result<Vec<PathBuf>> {
    let read = || fs::read_dir(dir)?.map(|e| e.map(|e| e.path())).collect::<io::Result<Vec<_>>>();
    read().map_err(|e| unsure(dir, &e))
}

fn starts(path: &Path, prefix: &str) -> bool {
    path.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(prefix.as_bytes()))
}

fn is_json(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.as_encoded_bytes().windows(5).any(|w| w == b".json"))
}

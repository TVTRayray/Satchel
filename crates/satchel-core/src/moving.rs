//! 更换存放路径：先复制，再校验，最后才改配置。旧目录留着，由用户确认后删除。
//!
//! 改配置文件是分界点：在它之前出任何问题，都照旧用原来的目录；复制出来的那份不会被认作存放目录，
//! 因为 `.satchel.json` 最后才写。换过之后在旧目录里留下 `.moved.json`，正等着锁的命令行不会再往里写。

use crate::{
    api::Satchel,
    config,
    error::{Error, IoContext, Result},
    fsx::{self, FORMAT, Stat},
    git,
    index::Index,
    layout::{MOVED, MovedRecord},
    names::shown,
    project::Registry,
};
use jiff::Timestamp;
use rustix::fs::Advice;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, FileTimes, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    time::Duration,
};

const MARKER: &str = ".satchel.json";
/// 从哪些目录换过来的，用户还没确认删除。
const OLD_ROOTS: &str = ".old-roots.json";
/// 只属于原来那个目录、不带过去的。
const LEFT_BEHIND: [&str; 4] = [".lock", MARKER, MOVED, OLD_ROOTS];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    pub from: PathBuf,
    pub to: PathBuf,
    pub files: u64,
    pub bytes: u64,
}

/// 换掉的、还没删除的存放目录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OldRoot {
    pub path: PathBuf,
    pub moved_at: Timestamp,
    id: String,
}

#[derive(Default, Serialize, Deserialize)]
struct OldRoots {
    format: u32,
    roots: Vec<OldRoot>,
}

#[derive(PartialEq, Eq)]
enum Kind {
    Dir,
    File,
    Link(PathBuf),
}

struct Item {
    rel: PathBuf,
    kind: Kind,
    stat: Stat,
    mode: u32,
    times: FileTimes,
}

impl Item {
    /// 目录只看还在不在：里面多了少了什么，清单自己看得出来。
    fn same(&self, other: &Item) -> bool {
        self.rel == other.rel && self.kind == other.kind && (self.kind == Kind::Dir || self.stat == other.stat)
    }
}

impl Satchel {
    /// 把整个存放目录换到 `to`，它必须已经存在而且是空的。`progress` 收到已处理和总共的字节数，
    /// 复制和校验各算一遍。
    pub fn change_root(&self, to: &Path, progress: &dyn Fn(u64, u64)) -> Result<Moved> {
        self.only_human("更换存放路径")?;
        let configured = config::expand(to)?;
        let to = self.check_new_root(&configured)?;
        let from = self.layout.root.clone();
        let session = self.begin()?;
        let items = walk(&from)?;
        let bytes: u64 = items.iter().filter(|i| i.kind == Kind::File).map(|i| i.stat.size).sum();
        check_space(&to, bytes)?;

        let mut made = Made { root: to.clone(), paths: Vec::new(), keep: false };
        let mut done = 0;
        let mut step = |n: u64| {
            done += n;
            progress(done, bytes * 2);
        };
        let hashes = copy(&from, &items, &mut made, &mut step)?;
        fsx::checkpoint("root-copied");
        for (item, hash) in items.iter().zip(&hashes) {
            let Some(hash) = hash else { continue };
            let copied = to.join(&item.rel);
            if &read_back(&copied).at("校验", &copied)? != hash {
                return Err(Error::Corrupt(format!("{} 复制后内容不一致，没有更换", shown(&copied))));
            }
            step(item.stat.size);
        }
        let moved_at = Timestamp::now();
        // 文件的时间比时钟略慢。隔一小会儿再核对，之后的改动时间就一定晚于 `moved_at`。
        std::thread::sleep(Duration::from_millis(20));
        let now = walk(&from)?;
        if let Some(changed) = first_difference(&items, &now) {
            return Err(Error::Busy(format!(
                "复制期间 {} 有改动，没有更换。请关掉正在改它的软件后重试",
                shown(&from.join(changed))
            )));
        }

        // 索引里可能有还没能写进 .meta.json 的标签和来源，要带过去。
        let index_dir = self.index_file.parent().unwrap_or(Path::new("/"));
        let index = Index::file(index_dir, &to);
        Index::delete(&index)?;
        session.index.copy_to(&index)?;
        let id = fsx::new_id();
        let mut old: OldRoots = fsx::read_json(&from.join(OLD_ROOTS))?.unwrap_or_default();
        old.format = FORMAT;
        // 换回以前用过的位置时，它就不再是旧目录了。
        old.roots.retain(|r| r.path != to);
        old.roots.push(OldRoot { path: from.clone(), moved_at, id: id.clone() });
        let tmp = to.join(".tmp");
        made.paths.push(to.join(OLD_ROOTS));
        fsx::write_json(&tmp, &to.join(OLD_ROOTS), &old)?;
        made.paths.push(to.join(MARKER));
        fs::copy(from.join(MARKER), to.join(MARKER)).at("写入", &to.join(MARKER))?;
        let dir = File::open(&to).at("打开", &to)?;
        rustix::fs::syncfs(&dir).map_err(io::Error::from).at("写入磁盘", &to)?;
        fsx::checkpoint("root-ready");
        self.config.save_root(&configured)?;
        made.keep = true;
        fsx::checkpoint("config-saved");
        // 已经换好了，写不成也只是不能替用户删旧目录。
        let record = MovedRecord { format: FORMAT, id, to: to.clone(), at: moved_at };
        let _ = fsx::write_json(&self.layout.tmp(), &from.join(MOVED), &record);
        let files = items.iter().filter(|i| i.kind == Kind::File).count() as u64;
        Ok(Moved { from, to, files, bytes })
    }

    fn check_new_root(&self, configured: &Path) -> Result<PathBuf> {
        let refuse = |why: String| Err(Error::BadRoot(format!("不能换到 {}：{why}", shown(configured))));
        let to = match configured.canonicalize() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return refuse("它不存在。请先新建一个空目录；如果在外接磁盘上，请先挂载".into());
            }
            other => other.at("打开目录", configured)?,
        };
        let from = &self.layout.root;
        if !to.is_dir() {
            return refuse("它不是目录".into());
        }
        if to.to_str().is_none() || configured.to_str().is_none() {
            return refuse("路径不是 UTF-8".into());
        }
        if &to == from {
            return refuse("它就是现在的存放路径".into());
        }
        if to.starts_with(from) || from.starts_with(&to) {
            return refuse("它和现在的存放路径互相包含".into());
        }
        if let Some(repo) = git::enclosing(&to) {
            return refuse(format!("它在 git 仓库 {} 里", shown(&repo)));
        }
        if self.index_file.starts_with(&to) {
            return refuse("它包含了索引目录".into());
        }
        let registry = Registry::load(&self.layout)?;
        let repos = registry.projects.iter().flat_map(|p| &p.repos);
        if let Some(repo) = repos.into_iter().find(|r| r.dir.starts_with(&to) || to.starts_with(&r.dir)) {
            return refuse(format!("它和代码目录 {} 互相包含", shown(&repo.dir)));
        }
        if fs::read_dir(&to).at("读取目录", &to)?.next().is_some() {
            return refuse("里面已有文件，要用空目录。如果是上次没换完留下的，确认里面没有别的东西后删掉再试".into());
        }
        Ok(to)
    }

    /// 换掉的、还在磁盘上的旧存放目录。
    pub fn old_roots(&self) -> Result<Vec<OldRoot>> {
        let known: OldRoots = fsx::read_json(&self.layout.root.join(OLD_ROOTS))?.unwrap_or_default();
        Ok(known.roots.into_iter().filter(|r| r.path != self.layout.root && r.path.join(MARKER).exists()).collect())
    }

    /// 删除旧存放目录。换走之后又有改动的不删，那些改动只有旧目录里有。
    pub fn delete_old_root(&self, path: &Path) -> Result<()> {
        self.only_human("删除旧存放目录")?;
        let _lock = self.layout.lock()?;
        let refuse = |why: &str| Err(Error::Invalid(format!("{} 没有删除：{why}", shown(path))));
        let list = self.layout.root.join(OLD_ROOTS);
        let mut known: OldRoots = fsx::read_json(&list)?.unwrap_or_default();
        if path == self.layout.root {
            return refuse("它是正在用的存放目录");
        }
        let Some(old) = known.roots.iter().find(|r| r.path == path).cloned() else {
            return refuse("它不在旧目录的记录里");
        };
        let left: Option<MovedRecord> = fsx::read_json(&path.join(MOVED))?;
        if left.is_none_or(|m| m.id != old.id) {
            return refuse("不能确定它就是换走的那个目录。请先打开它看看里面是什么，再决定要不要自己删除");
        }
        // 中间换过几次，或者移动过目录时，两边可能已经套在一起。
        let real = path.canonicalize().at("打开目录", path)?;
        if real != path || real.starts_with(&self.layout.root) || self.layout.root.starts_with(&real) {
            return refuse("它和现在的存放路径互相包含，或者位置已经变了");
        }
        let items = walk(path)?;
        let limit = i64::try_from(old.moved_at.as_nanosecond()).unwrap_or(0);
        // 目录的时间不看：新加进去的文件自己带着新的时间，而上次删到一半也会改动目录。
        if let Some(item) = items.iter().find(|i| i.kind != Kind::Dir && i.stat.ctime_ns > limit) {
            let shown = shown(&path.join(&item.rel));
            return refuse(&format!("换走之后 {shown} 又有改动，请先看看要不要留"));
        }
        // 只读的目录复制得过来，也要删得掉。
        for item in items.iter().filter(|i| i.kind == Kind::Dir && i.mode & 0o700 != 0o700) {
            let abs = path.join(&item.rel);
            fs::set_permissions(&abs, fs::Permissions::from_mode(0o700)).at("设置权限", &abs)?;
        }
        for item in items.iter().rev() {
            let abs = path.join(&item.rel);
            if item.kind == Kind::Dir { remove_dir(&abs) } else { fs::remove_file(&abs) }.at("删除", &abs)?;
        }
        // 认得出这是旧目录的两个文件最后删，前面中断了还能再来一次。
        for name in [".lock", OLD_ROOTS, MOVED, MARKER] {
            let _ = fs::remove_file(path.join(name));
        }
        // 可能是挂载点，删不掉就留个空目录。
        let _ = fs::remove_dir(path);
        let _ = Index::delete(&Index::file(self.index_file.parent().unwrap_or(Path::new("/")), path));
        known.roots.retain(|r| r.id != old.id);
        fsx::write_json(&self.layout.tmp(), &list, &known)
    }
}

/// `.tmp` 里只有写到一半的，不在清单里。
fn remove_dir(abs: &Path) -> io::Result<()> {
    if abs.file_name().is_some_and(|n| n == ".tmp") { fs::remove_dir_all(abs) } else { fs::remove_dir(abs) }
}

/// 上级在前。有读不了的就报错，不能悄悄漏掉。
fn walk(root: &Path) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(dir) = pending.pop() {
        let abs = root.join(&dir);
        let mut names = Vec::new();
        for entry in fs::read_dir(&abs).at("读取目录", &abs)? {
            names.push(entry.at("读取目录", &abs)?.file_name());
        }
        names.sort();
        for name in names {
            if dir.as_os_str().is_empty() && LEFT_BEHIND.iter().any(|n| name == *n) {
                continue;
            }
            let rel = dir.join(&name);
            let abs = root.join(&rel);
            let meta = fs::symlink_metadata(&abs).at("读取", &abs)?;
            let kind = if meta.is_dir() {
                if rel != Path::new(".tmp") {
                    pending.push(rel.clone());
                }
                Kind::Dir
            } else if meta.is_symlink() {
                Kind::Link(fs::read_link(&abs).at("读取", &abs)?)
            } else if meta.is_file() {
                Kind::File
            } else {
                return Err(Error::Invalid(format!("{} 不是普通文件，复制不了，请先移走", shown(&abs))));
            };
            let times = FileTimes::new().set_modified(meta.modified().at("读取", &abs)?);
            items.push(Item { rel, kind, stat: Stat::from(&meta), mode: meta.mode() & 0o7777, times });
        }
    }
    Ok(items)
}

fn first_difference<'a>(before: &'a [Item], now: &'a [Item]) -> Option<&'a Path> {
    let differs = before.iter().zip(now).find(|(a, b)| !a.same(b)).map(|(a, _)| a);
    let extra = || before.get(now.len()).or_else(|| now.get(before.len()));
    differs.or_else(extra).map(|i| i.rel.as_path())
}

fn check_space(to: &Path, bytes: u64) -> Result<()> {
    let free = rustix::fs::statvfs(to).map_err(io::Error::from).at("查看剩余空间", to)?;
    let free = free.f_bavail.saturating_mul(free.f_frsize);
    // 留一点余量给目录和小文件的零头。
    if free < bytes + bytes / 50 {
        let mb = |n: u64| n.div_ceil(1024 * 1024);
        return Err(Error::BadRoot(format!(
            "{} 的剩余空间不够：需要约 {} MB，还剩 {} MB",
            shown(to),
            mb(bytes + bytes / 50),
            mb(free)
        )));
    }
    Ok(())
}

/// 这次复制出来的东西，没换成就去掉。只删自己建的。
struct Made {
    root: PathBuf,
    paths: Vec<PathBuf>,
    keep: bool,
}

impl Drop for Made {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        for path in self.paths.iter().rev() {
            let is_dir = fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
            if is_dir {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
            }
        }
        for path in self.paths.iter().rev() {
            let is_dir = fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
            let _ = if is_dir { fs::remove_dir(path) } else { fs::remove_file(path) };
        }
    }
}

/// 返回每一项的哈希，不是文件的没有。
fn copy(from: &Path, items: &[Item], made: &mut Made, step: &mut dyn FnMut(u64)) -> Result<Vec<Option<String>>> {
    let to = made.root.clone();
    let mut hashes = Vec::with_capacity(items.len());
    for item in items {
        let (old, new) = (from.join(&item.rel), to.join(&item.rel));
        let mut hash = None;
        match &item.kind {
            Kind::Dir => {
                fs::DirBuilder::new().mode(0o700).create(&new).at("新建目录", &new)?;
                made.paths.push(new);
            }
            Kind::Link(target) => {
                symlink(target, &new).at("新建链接", &new)?;
                made.paths.push(new);
            }
            Kind::File => {
                let mut input = fsx::open_plain(&old).at("读取", &old)?;
                let mut options = OpenOptions::new();
                let mut output = options.write(true).create_new(true).mode(0o600).open(&new).at("新建", &new)?;
                made.paths.push(new.clone());
                hash = Some(fsx::hash_copy(&mut input, &mut output).at("复制", &old)?.0);
                output.set_times(item.times).at("设置时间", &new)?;
                output.set_permissions(fs::Permissions::from_mode(item.mode)).at("设置权限", &new)?;
                step(item.stat.size);
            }
        }
        hashes.push(hash);
    }
    // 目录的时间和权限等里面都写好了再设。
    for item in items.iter().rev().filter(|i| i.kind == Kind::Dir) {
        let new = to.join(&item.rel);
        let dir = File::open(&new).at("打开", &new)?;
        dir.set_times(item.times).at("设置时间", &new)?;
        dir.set_permissions(fs::Permissions::from_mode(item.mode)).at("设置权限", &new)?;
    }
    let dir = File::open(&to).at("打开", &to)?;
    rustix::fs::syncfs(&dir).map_err(io::Error::from).at("写入磁盘", &to)?;
    Ok(hashes)
}

/// 尽量从磁盘而不是缓存里读回来算哈希。
fn read_back(path: &Path) -> io::Result<String> {
    let mut file = fsx::open_plain(path)?;
    let _ = rustix::fs::fadvise(&file, 0, None, Advice::DontNeed);
    Ok(fsx::hash_copy(&mut file, &mut io::sink())?.0)
}

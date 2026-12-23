//! 替换文件内容，保证同一时刻外部软件保存的内容不丢。
//!
//! 先把新内容放进 `.swap/<编号>/held` 并写好 `record.json`，再与原文件原子交换，然后核对换出来的内容。
//! 不是预期的那份，就说明外部软件刚保存过：换回去，这次写入作废。每一步都可能被杀，
//! 换出来的内容始终在 `.swap` 里，由下一次操作的 [`recover`] 收尾。

use crate::{
    error::{Error, IoContext, Result},
    fsx::{self, FORMAT, Staged},
    layout::{Alert, Entry, Layout, TrashRecord},
    names::StorePath,
    scan::{EXTERNAL, Warning},
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
struct SwapRecord {
    format: u32,
    path: String,
    old: Entry,
    new_hash: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Replaced,
    /// 外部软件抢先保存过。原位置是它的内容，新内容没有写入。
    ChangedOutside,
}

/// 用 `staged` 替换 `abs`；`old` 是扫描时记录的、调用方已经留好基线的内容。
pub(crate) fn replace(layout: &Layout, path: &StorePath, old: &Entry, abs: &Path, staged: Staged) -> Result<Outcome> {
    let dir = layout.swap().join(fsx::new_id());
    fs::create_dir(&dir).at("新建目录", &dir)?;
    let record = SwapRecord { format: FORMAT, path: path.to_string(), old: old.clone(), new_hash: staged.hash.clone() };
    let swap = Swap { layout, path, held: dir.join("held"), aside: dir.join("aside"), dir, record };
    let prepared = fsx::write_json(&layout.tmp(), &swap.dir.join("record.json"), &swap.record)
        .and_then(|()| fs::rename(&staged.path, &swap.held).at("准备写入", &swap.held));
    if let Err(e) = prepared {
        swap.close();
        return Err(e);
    }
    staged.placed();
    fsx::checkpoint("swap-ready");
    match fsx::exchange(&swap.held, abs) {
        Ok(true) => swap.verify(abs),
        Ok(false) => swap.without_exchange(abs),
        // 原文件刚被外部删除或改名，不重新创建它。
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            swap.close();
            Ok(Outcome::ChangedOutside)
        }
        Err(e) => {
            swap.close();
            Err(e).at("写入", abs)
        }
    }
}

struct Swap<'a> {
    layout: &'a Layout,
    path: &'a StorePath,
    dir: PathBuf,
    /// 待写入的新内容；交换之后是换出来的内容。
    held: PathBuf,
    /// 文件系统不支持交换时，原文件先移到这里。
    aside: PathBuf,
    record: SwapRecord,
}

impl Swap<'_> {
    fn close(&self) {
        // 清不掉的由下次 recover 接着清。
        let _ = discard(&self.dir);
    }

    fn verify(&self, abs: &Path) -> Result<Outcome> {
        fsx::checkpoint("swapped");
        if self.is(&self.held, &self.record.old.hash) {
            self.close();
            return Ok(Outcome::Replaced);
        }
        // 换出来的是外部刚保存的内容，还给原位置。
        let first = fsx::hash_file(&self.held).ok().map(|(hash, _)| hash);
        match fsx::exchange(&self.held, abs) {
            Ok(_) => {}
            // 新内容又被外部删掉了：位置空着，直接放回。
            Err(e) if e.kind() == io::ErrorKind::NotFound => return self.put_back(&self.held, abs),
            Err(e) => return Err(e).at("还原", abs),
        }
        fsx::checkpoint("swapped-back");
        if !self.is(&self.held, &self.record.new_hash) {
            // 交换期间外部又保存过，手里这份比刚还回去的新。原位置若还是还回去的那份就再换一次，
            // 若又有更新的就不动它。总之最新的留在原位置，另一份进回收站。
            let untouched = first.is_some_and(|hash| self.is(abs, &hash));
            if untouched && fsx::exchange(&self.held, abs).is_err() {
                return self.put_back(&self.held, abs);
            }
            keep_in_trash(self.layout, &self.dir, self.path, &self.record.old, &self.held)?;
        }
        self.close();
        Ok(Outcome::ChangedOutside)
    }

    /// 退路：先移走原文件核对，再放入新内容。两次改名都不覆盖，期间原位置会短暂空缺。
    fn without_exchange(&self, abs: &Path) -> Result<Outcome> {
        match fsx::rename_noreplace(abs, &self.aside) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.close();
                return Ok(Outcome::ChangedOutside);
            }
            other => other.at("写入", abs)?,
        }
        fsx::checkpoint("moved-aside");
        if !self.is(&self.aside, &self.record.old.hash) {
            return self.put_back(&self.aside, abs);
        }
        match fsx::rename_noreplace(&self.held, abs) {
            Ok(()) => {
                self.close();
                Ok(Outcome::Replaced)
            }
            // 空缺期间外部又存了一份，以它为准。原内容一般已有基线，日志和大文件没有，要另外留下。
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if !self.layout.has_object(&self.record.old.hash, self.record.old.size) {
                    keep_in_trash(self.layout, &self.dir, self.path, &self.record.old, &self.aside)?;
                }
                self.close();
                Ok(Outcome::ChangedOutside)
            }
            Err(e) => {
                self.put_back(&self.aside, abs)?;
                Err(e).at("写入", abs)
            }
        }
    }

    fn put_back(&self, file: &Path, abs: &Path) -> Result<Outcome> {
        if fsx::rename_noreplace(file, abs).is_err() {
            keep_in_trash(self.layout, &self.dir, self.path, &self.record.old, file)?;
        }
        self.close();
        Ok(Outcome::ChangedOutside)
    }

    fn is(&self, file: &Path, hash: &str) -> bool {
        fsx::hash_file(file).is_ok_and(|(h, _)| h == hash)
    }
}

/// 记录最后删：只要里面还有内容就一定有记录，删到一半被杀也能接着收尾。
fn discard(dir: &Path) -> io::Result<()> {
    for name in ["held", "aside", "record.json"] {
        match fs::remove_file(dir.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => fsx::checkpoint("discarding"),
        }
    }
    fs::remove_dir(dir)
}

/// 收拾被杀进程留下的替换，返回收不了的。调用方持有锁。
pub(crate) fn recover(layout: &Layout) -> Result<Vec<Warning>> {
    let root = layout.swap();
    let mut stuck = Vec::new();
    for found in fs::read_dir(&root).at("读取目录", &root)? {
        let dir = found.at("读取目录", &root)?.path();
        // 只处理自己建的真实目录。符号链接会把下面的移动和删除带到存放路径外面。
        let ours = dir.file_name().and_then(|n| n.to_str()).is_some_and(fsx::valid_id) && fsx::is_real_dir(&dir);
        if !ours {
            let message = format!("{} 不是 Satchel 建的目录，没有处理；请用户看过后移走", dir.display());
            stuck.push(Warning { path: String::new(), message, urgent: true });
            continue;
        }
        if let Err(reason) = finish(layout, &dir) {
            // 不能删，也不能因此挡住所有命令。
            // 原因里可能带有文件位置，看得出属于哪个文件时按它过滤。
            let record = fsx::read_json::<SwapRecord>(&dir.join("record.json")).ok().flatten();
            let path = record.map(|r| r.path).filter(|p| StorePath::parse(p).is_some()).unwrap_or_default();
            let message = format!("有一次写入中断后无法收尾，内容还在 {}：{reason}", dir.display());
            stuck.push(Warning { path, message, urgent: true });
        }
    }
    Ok(stuck)
}

fn finish(layout: &Layout, dir: &Path) -> Result<()> {
    let Some(record) = fsx::read_json::<SwapRecord>(&dir.join("record.json"))? else {
        // 记录先写后删，没有记录的正常情况只有空目录。
        return fs::remove_dir(dir).at("清理没有记录的", dir);
    };
    let path = StorePath::parse(&record.path).ok_or_else(|| Error::Corrupt("记录里的位置不合格".into()))?;
    let (held, aside) = (dir.join("held"), dir.join("aside"));
    if aside.exists() {
        if let Some(reason) = layout.sealed(&path.task_key()) {
            return Err(Error::Corrupt(format!("所在的任务暂时不能写入，修好后会接着收尾：{reason}")));
        }
        // 原文件已移走、新内容还没放进去：放回原位。
        let abs = layout.locate(&path, true)?;
        if let Err(e) = fsx::rename_noreplace(&aside, &abs) {
            // 日志和大文件没有基线，这里就是唯一的一份；位置空着却放不回去时先留着，下次再试。
            let only = !layout.has_object(&record.old.hash, record.old.size);
            if only && e.kind() != io::ErrorKind::AlreadyExists {
                return Err(e).at("放回", &abs);
            }
            recover_one(layout, dir, &path, &record, &aside)?;
        }
    }
    if held.exists() {
        recover_one(layout, dir, &path, &record, &held)?;
    }
    discard(dir).at("清理", dir)
}

/// 新内容（还没换进去）和已有基线的旧内容不必留；其余是外部保存的，必须留下。
fn recover_one(layout: &Layout, dir: &Path, path: &StorePath, record: &SwapRecord, file: &Path) -> Result<()> {
    let (hash, _) = fsx::hash_file(file).at("读取", file)?;
    if hash == record.new_hash || hash == record.old.hash {
        return Ok(());
    }
    keep_in_trash(layout, dir, path, &record.old, file)
}

/// `dir` 是这次替换在 `.swap` 里的目录。
fn keep_in_trash(layout: &Layout, dir: &Path, path: &StorePath, old: &Entry, file: &Path) -> Result<()> {
    // 外部把文件换成了符号链接之类，没有内容可留。
    if !fs::symlink_metadata(file).at("读取", file)?.is_file() {
        return Ok(());
    }
    let (hash, size) = fsx::hash_file(file).at("读取", file)?;
    let now = Timestamp::now();
    let entry = Entry {
        // 原编号仍属于原位置的文件。
        id: fsx::new_id(),
        changed_at: now,
        changed_by: EXTERNAL.into(),
        hash,
        size,
        ..old.clone()
    };
    let record = TrashRecord {
        format: FORMAT,
        path: path.to_string(),
        entry,
        deleted_at: now,
        deleted_by: EXTERNAL.into(),
        external: false,
        restoring_to: None,
    };
    // 沿用替换的编号：移入之前被杀的话，收尾时还是同一个条目，不会多出一个空的。
    let own = dir.file_name().and_then(|n| n.to_str()).filter(|id| layout.trash_is_empty(id));
    let id = own.map_or_else(fsx::new_id, str::to_owned);
    layout.trash_file(file, &id, &record, path.name())?;
    layout.add_alerts(&[Alert::new(
        path.to_string(),
        format!("外部软件与 satchel 同时写入，外部的一份内容放进了回收站，编号 {id}"),
    )])
}

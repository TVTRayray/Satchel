//! 项目管理，只有界面能用：改客户和项目名、增减代码目录、取消登记，装卸提交前检查。资料文件不动。
//!
//! 改名是把项目目录整个换个位置，再改回收站和提示里记的位置。先写 `.rename.json`，
//! 中途被打断时由下一次操作的 [`finish_rename`] 接着做完。

use crate::{
    api::Satchel,
    config::Permissions,
    error::{Error, IoContext, Result},
    fsx::{self, FORMAT},
    hook,
    layout::{Alert, Layout, TrashRecord},
    names::{ProjectName, StorePath, printable, shown},
    project::{Project, Registry, RepoRef},
    scan::is_under,
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const RENAME: &str = ".rename.json";

#[derive(Serialize, Deserialize)]
struct RenameRecord {
    format: u32,
    from: String,
    to: String,
}

/// 改完后的登记，以及没能一起办成、但不影响登记的事。
#[derive(Debug, Clone)]
pub struct Managed {
    pub project: Project,
    pub notes: Vec<String>,
}

impl Satchel {
    /// 把 `name` 的登记改成 `to` 和 `repos`。去掉的代码目录里的提交前检查一并卸掉。
    pub fn edit_project(&self, name: &ProjectName, to: &ProjectName, repos: &[PathBuf]) -> Result<Managed> {
        self.only_human("改项目登记")?;
        let to = ProjectName::new(&to.client, &to.name)?;
        let session = self.begin()?;
        let registry = Registry::load(&self.layout)?;
        self.check_readable(&registry, name)?;
        let known = registry.get(name).ok_or_else(|| not_registered(name))?;
        let mut kept: Vec<RepoRef> = Vec::new();
        for dir in repos {
            let old = known.repos.iter().find(|r| &r.dir == dir);
            let repo = match (old, RepoRef::from_dir(dir, &self.layout)) {
                // 已经登记的目录可能暂时不在，照原样留着；后来才 git init 的，趁这时补上 git 目录。
                (Some(old), Ok(now)) if now.dir == old.dir && now.git_common_dir.is_some() => now,
                (Some(old), _) => old.clone(),
                (None, now) => now?,
            };
            if !kept.iter().any(|r| r.same(&repo)) {
                kept.push(repo);
            }
        }
        registry.check_free(name, &kept)?;
        if to != *name {
            let blocked = session
                .snap
                .sealed
                .iter()
                .find(|(dir, _)| is_under(dir, &name.to_string()) || is_under(&name.to_string(), dir));
            if let Some((dir, reason)) = blocked {
                return Err(Error::Corrupt(format!("{} 暂时不能动，没有改名：{reason}", printable(dir))));
            }
            self.check_vacant(&registry, &to)?;
        }
        let mut project = Project { name: name.clone(), repos: kept, registered_at: known.registered_at };
        registry.save(&self.layout, &project)?;
        if to != *name {
            if let Err(e) = rename(&self.layout, name, &to) {
                // 名称没改成，代码目录也不能只改一半。
                registry.save(&self.layout, known)?;
                return Err(e);
            }
            project.name = to;
        }
        let dropped = known.repos.iter().filter(|old| !project.repos.iter().any(|r| r.dir == old.dir));
        let notes = dropped.filter_map(|r| remove_hook(&r.dir)).collect();
        Ok(Managed { project, notes })
    }

    /// 只去掉登记，资料、旧版本和回收站都留着。返回没能一起办成的事。
    pub fn unregister(&self, name: &ProjectName) -> Result<Vec<String>> {
        self.only_human("取消项目登记")?;
        let _session = self.begin()?;
        let registry = Registry::load(&self.layout)?;
        let file = Registry::file(&self.layout, name);
        if registry.broken.iter().any(|b| &b.name == name) {
            // 读不出来的留给人看，挪开后就能重新登记。
            fs::rename(&file, fsx::aside_name(&file)).at("改名", &file)?;
            return Ok(Vec::new());
        }
        let known = registry.get(name).ok_or_else(|| not_registered(name))?;
        fs::remove_file(&file).at("删除", &file)?;
        // 一份资料也没有的，不留空目录。
        remove_if_empty(&self.layout, name);
        Ok(known.repos.iter().filter_map(|r| remove_hook(&r.dir)).collect())
    }

    /// 改五个开关，只影响命令行。
    pub fn set_permissions(&self, permissions: Permissions) -> Result<()> {
        self.only_human("改权限")?;
        self.config.save_permissions(permissions)
    }

    /// 给已登记的代码目录装上或卸掉提交前检查。命令行只能装，不能卸。返回要让用户知道的事。
    pub fn set_hook(&self, dir: &Path, on: bool) -> Result<Option<String>> {
        if !on {
            self.only_human("去掉提交前检查")?;
        }
        let registry = Registry::load(&self.layout)?;
        if !registry.projects.iter().any(|p| p.repos.iter().any(|r| r.dir == dir)) {
            return Err(Error::Invalid(format!("{} 不是登记过的代码目录", shown(dir))));
        }
        if on { hook::install(dir) } else { hook::remove(dir) }
    }

    /// 新名称没人用过：没有登记，也没有资料。
    fn check_vacant(&self, registry: &Registry, to: &ProjectName) -> Result<()> {
        self.check_readable(registry, to)?;
        let shown = printable(&to.to_string());
        if registry.get(to).is_some() {
            return Err(Error::Exists(format!("已经有项目 {shown}，没有改名")));
        }
        if self.has_material(to)? {
            return Err(Error::Exists(format!("存放目录或回收站里已有 {shown} 的资料，没有改名")));
        }
        // 写到一半的内容按位置记着属于谁，等它们收尾之后再改。
        let swap = self.layout.swap();
        let pending = fs::read_dir(&swap).at("读取目录", &swap)?.next().is_some();
        if pending || fs::symlink_metadata(self.layout.root.join(RENAME)).is_ok() {
            return Err(Error::Busy("有一次写入或改名中断后还没收尾，请先处理提示里说的问题，再改名".into()));
        }
        Ok(())
    }
}

fn not_registered(name: &ProjectName) -> Error {
    Error::NotFound(format!("没有登记项目 {}，可能刚被改过，请刷新后再试", printable(&name.to_string())))
}

fn remove_hook(dir: &Path) -> Option<String> {
    match hook::remove(dir) {
        Ok(note) => note,
        Err(e) => Some(format!("{} 的提交前检查没能去掉：{e}", shown(dir))),
    }
}

/// 目录里还有东西时删不掉，正好留着。
fn remove_if_empty(layout: &Layout, name: &ProjectName) {
    let client = layout.root.join(&name.client);
    let _ = fs::remove_dir(client.join(&name.name));
    let _ = fs::remove_dir(client);
}

fn rename(layout: &Layout, from: &ProjectName, to: &ProjectName) -> Result<()> {
    let journal = layout.root.join(RENAME);
    let (old, new) = (layout.root.join(&from.client).join(&from.name), layout.project_dir(to)?);
    let record = RenameRecord { format: FORMAT, from: from.to_string(), to: to.to_string() };
    let moved = fsx::write_json(&layout.tmp(), &journal, &record).and_then(|()| {
        fsx::checkpoint("rename-recorded");
        // `new` 是刚建的或登记中断留下的空目录。目标是空目录时 rename 会直接取代它，不空就失败。
        fs::rename(&old, &new).at("改名", &old)
    });
    if let Err(e) = moved {
        let _ = fs::remove_file(&journal);
        remove_if_empty(layout, to);
        return Err(e);
    }
    fsx::checkpoint("project-renamed");
    // 目录已经换好。剩下的没做完时，之后的每次操作都会接着做并给出提示。
    let _ = finish_rename(layout);
    Ok(())
}

/// 做完被打断的改名。没有要做的就什么也不做。
pub(crate) fn finish_rename(layout: &Layout) -> Result<()> {
    let journal = layout.root.join(RENAME);
    let record = match fsx::read_json::<RenameRecord>(&journal) {
        Ok(None) => return Ok(()),
        Ok(Some(record)) => record,
        Err(e) => return Err(e),
    };
    let (from, to) = (record.from.parse::<ProjectName>()?, record.to.parse::<ProjectName>()?);
    let registered = |name| Registry::file(layout, name).is_file();
    // 登记文件跟着目录走，看它在哪边就知道换过没有。
    if registered(&to) && !registered(&from) {
        for item in layout.trash()?.0 {
            let moved = |path: &str| {
                let path = StorePath::parse(path).filter(|p| p.project == from)?;
                Some(StorePath { project: to.clone(), ..path }.to_string())
            };
            let path = moved(&item.record.path);
            let restoring = item.record.restoring_to.as_deref().and_then(moved);
            if path.is_none() && restoring.is_none() {
                continue;
            }
            let record = TrashRecord {
                path: path.unwrap_or_else(|| item.record.path.clone()),
                restoring_to: restoring.or(item.record.restoring_to.clone()),
                ..item.record
            };
            fsx::write_json(&layout.tmp(), &layout.root.join(".trash").join(&item.id).join("entry.json"), &record)?;
        }
        let old = from.to_string();
        layout.rewrite_alerts(|alert: &mut Alert| {
            if is_under(&alert.path, &old) {
                alert.path = format!("{to}{}", &alert.path[old.len()..]);
            }
        })?;
        let _ = fs::remove_dir(layout.root.join(&from.client));
    } else {
        remove_if_empty(layout, &to);
    }
    match fs::remove_file(&journal) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e).at("清除", &journal),
        _ => Ok(()),
    }
}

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
    names::{ProjectName, SHARED_PROJECT, StorePath, Usage, check_name, printable, shown},
    project::{Project, Registry, RepoRef},
    scan::{Node, is_under},
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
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

    /// 修改 `[open_with]` 外部软件打开方式。
    pub fn set_open_with(&self, open_with: BTreeMap<String, String>) -> Result<()> {
        self.only_human("改外部打开方式")?;
        self.config.save_open_with(&open_with)
    }

    // ---- 任务、项目与客户目录管理 ----

    /// 在项目下新建一个空任务目录。不写 `.meta.json`，扫描时会保留空目录。
    pub fn create_task(&self, project: &ProjectName, task: &str) -> Result<()> {
        self.only_human("新建任务")?;
        check_name("任务", task)?;
        let _session = self.begin()?;
        let registry = Registry::load(&self.layout)?;
        if registry.get(project).is_none() {
            let known_client = registry.projects.iter().any(|p| p.name.client == project.client);
            let exists_on_disk = self.layout.root.join(&project.client).join(&project.name).is_dir();
            if project.name == SHARED_PROJECT && known_client {
                self.check_readable(&registry, project)?;
                registry.register(&self.layout, project, Vec::new())?;
            } else if !exists_on_disk {
                return Err(not_registered(project));
            }
        }
        let dir = self.layout.project_dir(project)?.join(task);
        if fs::symlink_metadata(&dir).is_ok() {
            return Err(Error::Exists(format!("任务“{}”已经存在", printable(task))));
        }
        self.layout.ensure_dir(&dir)
    }

    /// 改名或移动任务到同一项目或其他项目。回收站与提示里记的位置同步更新。
    pub fn move_task(
        &self,
        from_project: &ProjectName,
        from_task: &str,
        to_project: &ProjectName,
        to_task: &str,
    ) -> Result<()> {
        self.only_human("改名或移动任务")?;
        check_name("任务", to_task)?;
        let from_key = format!("{from_project}/{from_task}");
        let to_key = format!("{to_project}/{to_task}");
        if from_key == to_key {
            return Ok(());
        }
        let session = self.begin()?;
        let registry = Registry::load(&self.layout)?;
        if from_project != to_project && registry.get(to_project).is_none() {
            let known_client = registry.projects.iter().any(|p| p.name.client == to_project.client);
            if to_project.name == SHARED_PROJECT && known_client {
                self.check_readable(&registry, to_project)?;
                registry.register(&self.layout, to_project, Vec::new())?;
            } else {
                return Err(not_registered(to_project));
            }
        }
        let from_dir = self.layout.root.join(&from_project.client).join(&from_project.name).join(from_task);
        if !fsx::is_real_dir(&from_dir) {
            return Err(Error::NotFound(format!("没有找到任务 {}", printable(&from_key))));
        }
        if let Some((_, reason)) =
            session.snap.sealed.iter().find(|(dir, _)| is_under(dir, &from_key) || is_under(&from_key, dir))
        {
            return Err(Error::Corrupt(format!("{} 暂时不能动，没有移动：{reason}", printable(&from_key))));
        }
        let to_dir = self.layout.root.join(&to_project.client).join(&to_project.name).join(to_task);
        if fs::symlink_metadata(&to_dir).is_ok() {
            return Err(Error::Exists(format!("目标位置已有任务 {}", printable(&to_key))));
        }
        let swap = self.layout.swap();
        let pending = fs::read_dir(&swap).at("读取目录", &swap)?.next().is_some();
        if pending || fs::symlink_metadata(self.layout.root.join(RENAME)).is_ok() {
            return Err(Error::Busy("有一次写入或改名中断后还没收尾，请先处理提示里说的问题，再试".into()));
        }
        self.layout.project_dir(to_project)?;
        rename_task(&self.layout, &from_key, &to_key)
    }

    /// 删除任务：把里面的文件全部移入回收站，再删除空目录。返回移入回收站的文件数。
    pub fn delete_task(&self, project: &ProjectName, task: &str) -> Result<usize> {
        self.only_human("删除任务")?;
        let task_key = format!("{project}/{task}");
        let mut session = self.begin()?;
        if let Some((_, reason)) =
            session.snap.sealed.iter().find(|(dir, _)| is_under(dir, &task_key) || is_under(&task_key, dir))
        {
            return Err(Error::Corrupt(format!("{} 暂时不能动，没有删除：{reason}", printable(&task_key))));
        }
        let dir = self.layout.root.join(&project.client).join(&project.name).join(task);
        if !fsx::is_real_dir(&dir) {
            return Err(Error::NotFound(format!("没有找到任务 {}", printable(&task_key))));
        }
        let count = self.trash_nodes_under(&mut session, &task_key)?;
        remove_task_dir(&self.layout, &dir)?;
        session.snap.tasks.remove(&task_key);
        Ok(count)
    }

    /// 删除整个项目：所有文件移入回收站，取消登记并卸掉提交前检查，删除空目录。
    pub fn delete_project(&self, name: &ProjectName) -> Result<(usize, Vec<String>)> {
        self.only_human("删除项目")?;
        let prefix = name.to_string();
        let mut session = self.begin()?;
        if let Some((dir, reason)) =
            session.snap.sealed.iter().find(|(dir, _)| is_under(dir, &prefix) || is_under(&prefix, dir))
        {
            return Err(Error::Corrupt(format!("{} 暂时不能动，没有删除：{reason}", printable(dir))));
        }
        let count = self.trash_nodes_under(&mut session, &prefix)?;
        let tasks: Vec<String> = session.snap.tasks.iter().filter(|t| is_under(t, &prefix)).cloned().collect();
        for task_key in tasks {
            let dir = self.layout.root.join(&task_key);
            if fsx::is_real_dir(&dir) {
                remove_task_dir(&self.layout, &dir)?;
            }
            session.snap.tasks.remove(&task_key);
        }
        let registry = Registry::load(&self.layout)?;
        let mut notes = Vec::new();
        let file = Registry::file(&self.layout, name);
        if let Some(known) = registry.get(name) {
            let _ = fs::remove_file(&file);
            notes.extend(known.repos.iter().filter_map(|r| remove_hook(&r.dir)));
        } else if file.exists() {
            let _ = fs::remove_file(&file);
        }
        remove_if_empty(&self.layout, name);
        Ok((count, notes))
    }

    /// 客户改名：把该客户下所有项目迁移到新客户名下。若目标客户已有同名项目则拒绝。
    pub fn rename_client(&self, from: &str, to: &str) -> Result<usize> {
        self.only_human("客户改名")?;
        check_name("客户", to)?;
        if from == to {
            return Ok(0);
        }
        let session = self.begin()?;
        let registry = Registry::load(&self.layout)?;
        let mut names: BTreeSet<ProjectName> = registry
            .projects
            .iter()
            .map(|p| &p.name)
            .chain(registry.broken.iter().map(|b| &b.name))
            .filter(|p| p.client == from)
            .cloned()
            .collect();
        for task_key in &session.snap.tasks {
            let mut parts = task_key.splitn(3, '/');
            if let (Some(c), Some(p)) = (parts.next(), parts.next())
                && c == from
            {
                names.insert(ProjectName { client: c.into(), name: p.into() });
            }
        }
        if names.is_empty() {
            return Err(Error::NotFound(format!("没有找到客户 {}", printable(from))));
        }
        if let Some((dir, reason)) = session.snap.sealed.iter().find(|(dir, _)| is_under(dir, from)) {
            return Err(Error::Corrupt(format!("{} 暂时不能动，没有改名：{reason}", printable(dir))));
        }
        let pairs: Vec<(ProjectName, ProjectName)> = names
            .into_iter()
            .map(|old| {
                let new = ProjectName::new(to, &old.name)?;
                self.check_vacant(&registry, &new)?;
                Ok((old, new))
            })
            .collect::<Result<_>>()?;
        let count = pairs.len();
        for (old, new) in pairs {
            rename(&self.layout, &old, &new)?;
        }
        let _ = fs::remove_dir(self.layout.root.join(from));
        Ok(count)
    }

    /// 删除整个客户：旗下所有项目的文件移入回收站并取消登记。
    pub fn delete_client(&self, client: &str) -> Result<(usize, Vec<String>)> {
        self.only_human("删除客户")?;
        let session = self.begin()?;
        if let Some((dir, reason)) = session.snap.sealed.iter().find(|(dir, _)| is_under(dir, client)) {
            return Err(Error::Corrupt(format!("{} 暂时不能动，没有删除：{reason}", printable(dir))));
        }
        let registry = Registry::load(&self.layout)?;
        let mut names: BTreeSet<ProjectName> = registry
            .projects
            .iter()
            .map(|p| &p.name)
            .chain(registry.broken.iter().map(|b| &b.name))
            .filter(|p| p.client == client)
            .cloned()
            .collect();
        for task_key in &session.snap.tasks {
            let mut parts = task_key.splitn(3, '/');
            if let (Some(c), Some(p)) = (parts.next(), parts.next())
                && c == client
            {
                names.insert(ProjectName { client: c.into(), name: p.into() });
            }
        }
        drop(session);
        let mut total = 0;
        let mut notes = Vec::new();
        for project in names {
            let (n, more) = self.delete_project(&project)?;
            total += n;
            notes.extend(more);
        }
        let _ = fs::remove_dir(self.layout.root.join(client));
        Ok((total, notes))
    }

    fn trash_nodes_under(&self, session: &mut crate::api::Session, prefix: &str) -> Result<usize> {
        let targets: Vec<Node> =
            session.snap.nodes.values().filter(|n| is_under(&n.path.to_string(), prefix)).cloned().collect();
        if targets.is_empty() {
            return Ok(0);
        }
        let mut touched_tasks = BTreeSet::new();
        let now = Timestamp::now();
        session.index.begin()?;
        for node in &targets {
            let abs = self.layout.locate(&node.path, false)?;
            let record = TrashRecord {
                format: FORMAT,
                path: node.path.to_string(),
                entry: node.entry.clone(),
                deleted_at: now,
                deleted_by: "我".into(),
                external: false,
                restoring_to: None,
            };
            let id = fsx::new_id();
            self.layout.trash_file(&abs, &id, &record, node.path.name())?;
            session.snap.nodes.remove(&record.path);
            session.index.remove(&record.path)?;
            touched_tasks.insert(node.path.task_key());
        }
        session.index.commit()?;
        for task_key in touched_tasks {
            let _ = session.snap.write_meta(&self.layout, &task_key);
        }
        Ok(targets.len())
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

fn remove_task_dir(_layout: &Layout, dir: &Path) -> Result<()> {
    for usage in Usage::ALL {
        let _ = fs::remove_dir(dir.join(usage.as_str()));
    }
    let meta = dir.join(".meta.json");
    if meta.exists() {
        let _ = fs::remove_file(&meta);
    }
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Io {
            context: format!("目录 {} 里还有未受管理的子目录或隐藏文件，未能删空", shown(dir)),
            source: e,
        }),
    }
}

fn rename_task(layout: &Layout, from_key: &str, to_key: &str) -> Result<()> {
    let journal = layout.root.join(RENAME);
    let (old, new) = (layout.root.join(from_key), layout.root.join(to_key));
    let record = RenameRecord { format: FORMAT, from: from_key.into(), to: to_key.into() };
    let moved = fsx::write_json(&layout.tmp(), &journal, &record).and_then(|()| {
        fsx::checkpoint("rename-recorded");
        fs::rename(&old, &new).at("改名", &old)
    });
    if let Err(e) = moved {
        let _ = fs::remove_file(&journal);
        return Err(e);
    }
    fsx::checkpoint("task-renamed");
    let _ = finish_rename(layout);
    Ok(())
}

/// 做完被打断的改名（支持 2 段项目改名与 3 段任务改名）。没有要做的就什么也不做。
pub(crate) fn finish_rename(layout: &Layout) -> Result<()> {
    let journal = layout.root.join(RENAME);
    let record = match fsx::read_json::<RenameRecord>(&journal) {
        Ok(None) => return Ok(()),
        Ok(Some(record)) => record,
        Err(e) => return Err(e),
    };
    let is_task = record.from.split('/').count() == 3 && record.to.split('/').count() == 3;
    if is_task {
        let old_exists = layout.root.join(&record.from).exists();
        let new_exists = layout.root.join(&record.to).exists();
        if new_exists && !old_exists {
            rewrite_paths(layout, &record.from, &record.to)?;
        }
    } else {
        let (from, to) = (record.from.parse::<ProjectName>()?, record.to.parse::<ProjectName>()?);
        let moved = layout.root.join(&to.client).join(&to.name).exists()
            && !layout.root.join(&from.client).join(&from.name).exists();
        if moved {
            rewrite_paths(layout, &record.from, &record.to)?;
            let _ = fs::remove_dir(layout.root.join(&from.client));
        } else {
            remove_if_empty(layout, &to);
        }
    }
    match fs::remove_file(&journal) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e).at("清除", &journal),
        _ => Ok(()),
    }
}

fn rewrite_paths(layout: &Layout, from_prefix: &str, to_prefix: &str) -> Result<()> {
    let remap = |path: &str| -> Option<String> {
        if !is_under(path, from_prefix) {
            return None;
        }
        let rewritten = format!("{to_prefix}{}", &path[from_prefix.len()..]);
        StorePath::parse(&rewritten).map(|p| p.to_string())
    };
    for item in layout.trash()?.0 {
        let path = remap(&item.record.path);
        let restoring = item.record.restoring_to.as_deref().and_then(remap);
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
    layout.rewrite_alerts(|alert: &mut Alert| {
        if is_under(&alert.path, from_prefix) {
            alert.path = format!("{to_prefix}{}", &alert.path[from_prefix.len()..]);
        }
    })
}

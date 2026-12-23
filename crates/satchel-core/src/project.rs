//! 项目登记，以及由当前目录找到所属项目。

use crate::{
    error::{Error, IoContext, Result},
    fsx::{self, FORMAT},
    git,
    layout::Layout,
    names::{ProjectName, check_name, printable, shown},
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const FILE: &str = ".project.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRef {
    /// 代码目录；git 仓库记主工作树的位置。
    pub dir: PathBuf,
    /// 所有 worktree 共用的 git 目录；不是 git 仓库时没有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_common_dir: Option<PathBuf>,
}

impl RepoRef {
    pub(crate) fn from_dir(dir: &Path, layout: &Layout) -> Result<RepoRef> {
        let real = dir.canonicalize().at("打开代码目录", dir)?;
        if !real.is_dir() {
            return Err(Error::Invalid(format!("{} 不是目录", shown(&real))));
        }
        let repo = match git::discover(&real) {
            Some(repo) => RepoRef { dir: git::main_top(&repo), git_common_dir: Some(repo.common) },
            None => RepoRef { dir: real, git_common_dir: None },
        };
        if layout.root.starts_with(&repo.dir) || repo.dir.starts_with(&layout.root) {
            return Err(Error::Invalid(format!(
                "代码目录 {} 与存放路径 {} 互相包含，不能登记",
                shown(&repo.dir),
                shown(&layout.root)
            )));
        }
        if repo.dir.to_str().is_none() {
            return Err(Error::Invalid("代码目录的路径不是 UTF-8，无法登记".into()));
        }
        Ok(repo)
    }

    pub(crate) fn same(&self, other: &RepoRef) -> bool {
        let git = |common: &PathBuf| self.recorded(common) || self.now_uses(common);
        self.dir == other.dir || other.git_common_dir.as_ref().is_some_and(git)
    }

    fn recorded(&self, common: &Path) -> bool {
        self.git_common_dir.as_deref() == Some(common)
    }

    /// 登记之后才 `git init`，或用户手工写的登记，记录里没有 git 目录，要到磁盘上看。
    fn now_uses(&self, common: &Path) -> bool {
        git::common_dir(&self.dir.join(".git")).as_deref() == Some(common)
    }
}

#[derive(Debug, Clone)]
pub struct Project {
    pub name: ProjectName,
    pub repos: Vec<RepoRef>,
    pub registered_at: Timestamp,
}

#[derive(Serialize, Deserialize)]
struct ProjectFile {
    format: u32,
    registered_at: Timestamp,
    repos: Vec<RepoRef>,
}

pub(crate) struct Registry {
    pub projects: Vec<Project>,
    pub broken: Vec<BrokenProject>,
}

/// 登记文件还在但读不出来的项目。
#[derive(Debug, Clone)]
pub struct BrokenProject {
    pub name: ProjectName,
    pub message: String,
}

impl Registry {
    pub fn load(layout: &Layout) -> Result<Registry> {
        let mut registry = Registry { projects: Vec::new(), broken: Vec::new() };
        for client in real_dirs(&layout.root)? {
            for name in real_dirs(&layout.root.join(&client))? {
                let name = ProjectName { client: client.clone(), name };
                match fsx::read_json::<ProjectFile>(&Registry::file(layout, &name)) {
                    Ok(None) => {}
                    Ok(Some(file)) => {
                        registry.projects.push(Project { name, repos: file.repos, registered_at: file.registered_at })
                    }
                    Err(e) => registry.broken.push(BrokenProject {
                        name,
                        message: format!("{e}。项目里的资料没有受影响；请用户修好这个文件，或把它移走后重新登记"),
                    }),
                }
            }
        }
        registry.projects.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(registry)
    }

    /// 登记文件的位置。
    pub fn file(layout: &Layout, name: &ProjectName) -> PathBuf {
        layout.root.join(&name.client).join(&name.name).join(FILE)
    }

    pub fn get(&self, name: &ProjectName) -> Option<&Project> {
        self.projects.iter().find(|p| &p.name == name)
    }

    /// 先按 git 仓库认（worktree 可以在任何位置），再按目录包含关系认，取最深的一个。
    pub fn find(&self, dir: &Path) -> Result<Option<&Project>> {
        let repo = git::discover(dir);
        if let Some(repo) = &repo {
            let found = self.matching(|r| r.recorded(&repo.common));
            if !found.is_empty() {
                return only(found, dir).map(Some);
            }
        }
        for parent in dir.ancestors() {
            let found = self.matching(|r| r.dir == parent);
            if !found.is_empty() {
                return only(found, dir).map(Some);
            }
        }
        // 放在别处的 worktree，记录里又没有它的 git 目录。要逐个去看各项目的代码目录，所以放在最后。
        let found = repo.map(|repo| self.matching(|r| r.now_uses(&repo.common))).unwrap_or_default();
        if found.is_empty() { Ok(None) } else { only(found, dir).map(Some) }
    }

    fn matching(&self, test: impl Fn(&RepoRef) -> bool) -> Vec<&Project> {
        self.projects.iter().filter(|p| p.repos.iter().any(&test)).collect()
    }

    /// 登记项目；项目已存在时只追加代码目录。调用方要持有锁，并确认没有读不出来的同名登记。
    pub fn register(&self, layout: &Layout, name: &ProjectName, repos: Vec<RepoRef>) -> Result<Project> {
        check_name("客户", &name.client)?;
        check_name("项目", &name.name)?;
        self.check_free(name, &repos)?;
        let mut project = self.get(name).cloned().unwrap_or_else(|| Project {
            name: name.clone(),
            repos: Vec::new(),
            registered_at: Timestamp::now(),
        });
        for repo in repos {
            // 登记时还不是 git 仓库、后来 git init 的，重新登记一次就能补上 git 目录。
            match project.repos.iter_mut().find(|r| r.same(&repo)) {
                Some(known) => *known = repo,
                None => project.repos.push(repo),
            }
        }
        self.save(layout, &project)?;
        Ok(project)
    }

    /// 一个代码目录只能属于一个项目。
    pub fn check_free(&self, name: &ProjectName, repos: &[RepoRef]) -> Result<()> {
        for repo in repos {
            if let Some(owner) = self.matching(|r| r.same(repo)).into_iter().find(|p| &p.name != name) {
                return Err(Error::Exists(format!(
                    "{} 已经登记给项目 {}",
                    shown(&repo.dir),
                    printable(&owner.name.to_string())
                )));
            }
        }
        Ok(())
    }

    /// 写登记文件。调用方要持有锁，并确认过内容。
    pub fn save(&self, layout: &Layout, project: &Project) -> Result<()> {
        let path = layout.project_dir(&project.name)?.join(FILE);
        fsx::checkpoint("project-dir");
        let file = ProjectFile { format: FORMAT, registered_at: project.registered_at, repos: project.repos.clone() };
        fsx::write_json(&layout.tmp(), &path, &file)
    }
}

fn only<'a>(found: Vec<&'a Project>, dir: &Path) -> Result<&'a Project> {
    match found.as_slice() {
        [one] => Ok(one),
        many => Err(Error::Ambiguous(format!(
            "{} 同时登记给了多个项目：{}。请用户检查这些项目目录里的 {FILE}",
            shown(dir),
            many.iter().map(|p| printable(&p.name.to_string())).collect::<Vec<_>>().join("、")
        ))),
    }
}

/// 不含符号链接和点开头的目录。
fn real_dirs(dir: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Err(e) if matches!(e.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound) => return Ok(vec![]),
        other => other.at("读取目录", dir)?,
    };
    Ok(entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect())
}

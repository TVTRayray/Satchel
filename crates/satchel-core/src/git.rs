//! 识别 git 仓库和 worktree。只读文件，不调用 git，因此不会刷新或锁住项目的 git index。

use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Repo {
    /// 当前工作树的根目录。
    pub top: PathBuf,
    /// 所有 worktree 共用的 git 目录，用它判断是不是同一个仓库。
    pub common: PathBuf,
}

/// `dir` 应是已解析的绝对路径。
pub(crate) fn discover(dir: &Path) -> Option<Repo> {
    dir.ancestors().find_map(|top| {
        let common = common_dir(&top.join(".git"))?;
        Some(Repo { top: top.to_path_buf(), common })
    })
}

/// `.git` 所指的、各 worktree 共用的 git 目录；不是仓库时没有。
pub(crate) fn common_dir(dot_git: &Path) -> Option<PathBuf> {
    if dot_git.is_dir() {
        return dot_git.join("HEAD").exists().then(|| dot_git.canonicalize().ok())?;
    }
    let text = fs::read_to_string(dot_git).ok()?;
    let git_dir = dot_git.parent()?.join(text.strip_prefix("gitdir:")?.trim());
    // worktree 的 git 目录里有 commondir；子模块没有，它自己就是一个独立仓库。
    let common = match fs::read_to_string(git_dir.join("commondir")) {
        Ok(rel) => git_dir.join(rel.trim()),
        Err(_) => git_dir,
    };
    common.canonicalize().ok()
}

/// 主工作树的目录；裸仓库没有主工作树，用当前工作树。
pub(crate) fn main_top(repo: &Repo) -> PathBuf {
    match (repo.common.file_name(), repo.common.parent()) {
        (Some(name), Some(parent)) if name == ".git" => parent.to_path_buf(),
        _ => repo.top.clone(),
    }
}

/// `dir` 位于哪个仓库内（含裸仓库、`.git` 目录内部、指向已失效的 worktree）。
pub(crate) fn enclosing(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|p| {
            let dot = p.join(".git");
            is_git_dir(&dot) || is_git_dir(p) || fs::read_to_string(&dot).is_ok_and(|t| t.starts_with("gitdir:"))
        })
        .map(Path::to_path_buf)
}

/// 文件在哪个 git 仓库里。在仓库里的只能复制存入，不能移动。
pub fn repo_of(file: &Path) -> Option<PathBuf> {
    enclosing(&file.canonicalize().ok()?)
}

fn is_git_dir(p: &Path) -> bool {
    p.join("HEAD").is_file() && p.join("objects").is_dir() && p.join("refs").is_dir()
}

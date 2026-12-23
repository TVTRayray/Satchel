//! 提交前检查：装在本地 `.git/hooks/pre-commit`，不改仓库内容。
//!
//! 脚本不依赖 `satchel` 命令，图形 git 客户端里找不到命令时也照样有效。

use crate::{
    config,
    error::{Error, IoContext, Result},
    fsx, git,
    names::shown,
};
use std::{
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

const SCRIPT: &str = include_str!("pre-commit.sh");
/// 我们的脚本第二行都以它开头，后面是版本号。
const MARK: &str = "# satchel-pre-commit ";
const NAME: &str = "pre-commit";
/// 原来就有的检查改成这个名字，由我们的脚本接着运行。
const NEXT: &str = "pre-commit.before-satchel";

/// 一个代码目录的提交前检查现在怎么样。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookState {
    /// 不是 git 仓库，或者目录不在了。
    NoRepo,
    Off,
    On,
    /// 装过，但与现在的版本不同，可以重装。
    Outdated,
    /// 装了也不起作用，附原因。
    Unusable(String),
}

/// 会运行 git 读取设置，只在后台线程里调用。
pub fn hook_state(dir: &Path) -> HookState {
    let Some(repo) = git::discover(dir).filter(|r| r.top == dir) else { return HookState::NoRepo };
    let hooks = match hooks_dir(&repo) {
        Ok(hooks) => hooks,
        Err(e) => return HookState::Unusable(e.to_string()),
    };
    let path = hooks.join(NAME);
    match installed(&path) {
        Some(text) if text == SCRIPT && is_executable(&path) => HookState::On,
        Some(_) => HookState::Outdated,
        None => HookState::Off,
    }
}

/// 装上或升级。原来就有的检查保留，在我们的后面运行。
pub(crate) fn install(dir: &Path) -> Result<()> {
    let repo =
        git::discover(dir).ok_or_else(|| Error::Invalid(format!("{} 不是 git 仓库，不能装提交前检查", shown(dir))))?;
    let hooks = hooks_dir(&repo)?;
    fs::create_dir_all(&hooks).at("新建目录", &hooks)?;
    let path = hooks.join(NAME);
    let staged = fsx::stage(&hooks, &mut SCRIPT.as_bytes())?;
    fs::set_permissions(&staged.path, fs::Permissions::from_mode(0o755)).at("设置权限", &staged.path)?;
    if installed(&path).is_none() && fs::symlink_metadata(&path).is_ok() {
        let next = hooks.join(NEXT);
        fsx::rename_noreplace(&path, &next).map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => Error::Exists(format!(
                "{} 已经存在，没法给原来的 pre-commit 腾位置，没有安装。请先看看这个文件还要不要",
                shown(&next)
            )),
            _ => Error::Io { context: format!("改名 {} 失败", shown(&path)), source: e },
        })?;
    }
    fs::rename(&staged.path, &path).at("安装", &path)?;
    staged.placed();
    Ok(())
}

/// 去掉我们装的，把原来的检查放回去。不是我们装的不动。
pub(crate) fn remove(dir: &Path) -> Result<()> {
    let Some(repo) = git::discover(dir) else { return Ok(()) };
    // 后来改了 core.hooksPath 的，当初装的还在这里。
    let hooks = repo.common.join("hooks");
    let (path, next) = (hooks.join(NAME), hooks.join(NEXT));
    if installed(&path).is_none() {
        return Ok(());
    }
    if fs::symlink_metadata(&next).is_ok() {
        fs::rename(&next, &path).at("放回", &path)
    } else {
        fs::remove_file(&path).at("删除", &path)
    }
}

/// 我们装的脚本的内容；没装或是别人的就没有。
fn installed(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    text.lines().nth(1).is_some_and(|l| l.starts_with(MARK)).then_some(text)
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o100 != 0)
}

/// git 实际会用的 hooks 目录。设了 `core.hooksPath` 时 `.git/hooks` 不起作用，而它指向的地方
/// 可能在仓库里或被多个仓库共用，不去改。
fn hooks_dir(repo: &git::Repo) -> Result<PathBuf> {
    let failed = |why: String| Error::Invalid(format!("看不出 {} 用哪个 hooks 目录：{why}", shown(&repo.top)));
    let mut git = Command::new("git");
    // 从 git 的 hook 或别的仓库里启动时，这些变量会让它看错仓库。
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE", "GIT_PREFIX"] {
        git.env_remove(var);
    }
    let out = git
        .current_dir(&repo.top)
        .args(["rev-parse", "--path-format=absolute", "--git-path", "hooks"])
        .output()
        .map_err(|e| failed(format!("运行 git 失败：{e}")))?;
    if !out.status.success() {
        return Err(failed(String::from_utf8_lossy(&out.stderr).trim().to_owned()));
    }
    let used = String::from_utf8(out.stdout).map_err(|_| failed("路径不是 UTF-8".into()))?;
    let used = config::resolve(Path::new(used.trim_end_matches('\n')));
    if used != repo.common.join("hooks") {
        return Err(Error::Invalid(format!(
            "{} 实际用的 hooks 目录是 {}（多半设了 core.hooksPath），装在 .git/hooks 里不起作用",
            shown(&repo.top),
            shown(&used)
        )));
    }
    Ok(used)
}

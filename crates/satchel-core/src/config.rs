//! 配置文件：存放路径、五个权限开关和外部软件。命令行只读它，由用户本人修改。

use crate::error::{Error, IoContext, Result};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env, fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Permissions {
    pub add: bool,
    pub view: bool,
    pub edit: bool,
    pub delete: bool,
    pub cross_project: bool,
}

impl Default for Permissions {
    fn default() -> Self {
        Permissions { add: true, view: true, edit: true, delete: true, cross_project: false }
    }
}

// 不认识的键一律报错：把 view 写成 veiw 时，不能悄悄按默认的"开"执行。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    root: String,
    #[serde(default)]
    permissions: Permissions,
    #[serde(default)]
    open_with: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub path: PathBuf,
    pub root: PathBuf,
    pub permissions: Permissions,
    /// 界面用哪个外部软件打开哪类文件：键是小写的扩展名或类型名，值是命令。
    pub open_with: BTreeMap<String, String>,
}

impl Config {
    /// 配置文件的位置，不管它在不在。
    pub fn location() -> Result<PathBuf> {
        Ok(xdg_dir("XDG_CONFIG_HOME", ".config")?.join("satchel/config.toml"))
    }

    pub fn load() -> Result<Config> {
        let path = Config::location()?;
        let text = match fs::read_to_string(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Error::ConfigMissing(path)),
            other => other.at("读取配置", &path)?,
        };
        let file: ConfigFile = toml::from_str(&text)
            .map_err(|e| Error::Config(format!("配置文件 {} 有错误，所有命令都不会执行：\n{e}", path.display())))?;
        let root = match file.root.strip_prefix("~/") {
            Some(rest) => home()?.join(rest),
            None => PathBuf::from(&file.root),
        };
        if !root.is_absolute() {
            return Err(Error::Config(format!(
                "配置文件 {} 里的 root 必须是绝对路径或以 ~/ 开头，现在是 {:?}",
                path.display(),
                file.root
            )));
        }
        let open_with =
            file.open_with.into_iter().map(|(k, v)| (k.trim_start_matches('.').to_lowercase(), v)).collect();
        Ok(Config { path, root, permissions: file.permissions, open_with })
    }
}

/// 索引放在这里；它可以随时删除。
pub(crate) fn index_dir() -> Result<PathBuf> {
    Ok(xdg_dir("XDG_DATA_HOME", ".local/share")?.join("satchel/index"))
}

/// XDG 规范要求忽略相对路径的取值。
fn xdg_dir(var: &str, fallback: &str) -> Result<PathBuf> {
    match env::var_os(var).map(PathBuf::from) {
        Some(dir) if dir.is_absolute() => Ok(dir),
        _ => Ok(home()?.join(fallback)),
    }
}

fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| Error::Config("没有设置 HOME，找不到配置目录".into()))
}

/// 解析符号链接；路径还不存在时，解析到最深的已有上级为止。
pub(crate) fn resolve(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut base = path;
    loop {
        if let Ok(real) = base.canonicalize() {
            return rest.iter().rev().fold(real, |p, name| p.join(name));
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                base = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

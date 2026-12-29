//! 配置文件：存放路径、五个权限开关和外部软件。命令行只读它；用户在界面里改，也可以直接改文件，
//! 所以写入时只动要改的那几个值，注释和其他内容原样留着。

use crate::{
    error::{Error, IoContext, Result},
    fsx::{self, Staged},
    layout::Layout,
    names::shown,
};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env, fs, io,
    path::{Path, PathBuf},
};
use toml_edit::{DocumentMut, Item, Table, Value};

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
        Config::read(Config::location()?)
    }

    /// 读指定的配置文件。
    pub fn read(path: PathBuf) -> Result<Config> {
        let text = match fs::read_to_string(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Error::ConfigMissing(path)),
            other => other.at("读取配置", &path)?,
        };
        let file = parse(&path, &text)?;
        let root = expand(Path::new(&file.root)).map_err(|_| {
            Error::Config(format!(
                "配置文件 {} 里的 root 必须是绝对路径或以 ~/ 开头，现在是 {:?}",
                path.display(),
                file.root
            ))
        })?;
        let open_with =
            file.open_with.into_iter().map(|(k, v)| (k.trim_start_matches('.').to_lowercase(), v)).collect();
        Ok(Config { path, root, permissions: file.permissions, open_with })
    }

    /// 第一次使用时新建配置。存放目录要由用户先建好；已有配置时不覆盖。
    pub fn create(path: &Path, root: &Path) -> Result<()> {
        let root = expand(root)?;
        Layout::open(&root)?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).at("新建目录", dir)?;
        }
        let mut doc = DocumentMut::new();
        set_root(&mut doc, &root)?;
        set_permissions(&mut doc, Permissions::default());
        let staged = check(path, &doc)?;
        fsx::rename_noreplace(&staged.path, path).at("新建配置", path)?;
        staged.placed();
        Ok(())
    }

    pub(crate) fn save_root(&self, root: &Path) -> Result<()> {
        self.rewrite(|doc| set_root(doc, root))
    }

    pub(crate) fn save_permissions(&self, permissions: Permissions) -> Result<()> {
        self.rewrite(|doc| {
            set_permissions(doc, permissions);
            Ok(())
        })
    }

    pub(crate) fn save_open_with(&self, open_with: &BTreeMap<String, String>) -> Result<()> {
        self.rewrite(|doc| {
            set_open_with(doc, open_with);
            Ok(())
        })
    }

    fn rewrite(&self, change: impl FnOnce(&mut DocumentMut) -> Result<()>) -> Result<()> {
        // 配置文件可能是指向别处的链接，改它指向的那个，不把链接换成普通文件。
        let path = self.path.canonicalize().at("打开配置", &self.path)?;
        let text = fs::read_to_string(&path).at("读取配置", &path)?;
        parse(&path, &text)?;
        let mut doc: DocumentMut = text.parse().map_err(|e| Error::Config(format!("{} 有错误：{e}", shown(&path))))?;
        change(&mut doc)?;
        let staged = check(&path, &doc)?;
        let mode = fs::metadata(&path).at("读取配置", &path)?.permissions();
        fs::set_permissions(&staged.path, mode).at("设置权限", &staged.path)?;
        fs::rename(&staged.path, &path).at("写入配置", &path)?;
        staged.placed();
        Ok(())
    }
}

/// 写到配置文件旁边，等着换上去。写出来的先确认自己读得懂。
fn check(path: &Path, doc: &DocumentMut) -> Result<Staged> {
    let text = doc.to_string();
    parse(path, &text)?;
    fsx::stage(path.parent().unwrap_or(Path::new("/")), &mut text.as_bytes())
}

fn parse(path: &Path, text: &str) -> Result<ConfigFile> {
    toml::from_str(text)
        .map_err(|e| Error::Config(format!("配置文件 {} 有错误，所有命令都不会执行：\n{e}", path.display())))
}

fn set_root(doc: &mut DocumentMut, root: &Path) -> Result<()> {
    let root = root.to_str().ok_or_else(|| Error::BadRoot("存放路径不是 UTF-8，无法使用".into()))?;
    put(doc.entry("root").or_insert(Item::None), root.into());
    Ok(())
}

fn set_permissions(doc: &mut DocumentMut, p: Permissions) {
    let section = doc.entry("permissions").or_insert(Item::Table(Table::new()));
    let values =
        [("add", p.add), ("view", p.view), ("edit", p.edit), ("delete", p.delete), ("cross_project", p.cross_project)];
    for (key, on) in values {
        put(&mut section[key], on.into());
    }
}

fn set_open_with(doc: &mut DocumentMut, open_with: &BTreeMap<String, String>) {
    let cleaned: BTreeMap<String, String> = open_with
        .iter()
        .map(|(k, v)| (k.trim().trim_start_matches('.').to_lowercase(), v.trim().to_owned()))
        .filter(|(k, v)| !k.is_empty() && !v.is_empty())
        .collect();
    if cleaned.is_empty() {
        doc.remove("open_with");
        return;
    }
    let section = doc.entry("open_with").or_insert(Item::Table(Table::new()));
    if let Some(table) = section.as_table_mut() {
        let keys: Vec<String> = table.iter().map(|(k, _)| k.to_owned()).collect();
        for key in keys {
            if !cleaned.contains_key(&key) {
                table.remove(&key);
            }
        }
        for (k, v) in cleaned {
            put(&mut table[&k], v.into());
        }
    }
}

/// 换掉值，留着同一行的注释。
fn put(item: &mut Item, mut new: Value) {
    if let Some(old) = item.as_value() {
        *new.decor_mut() = old.decor().clone();
    }
    *item = Item::Value(new);
}

/// 把开头的 `~` 换成主目录；其余必须是绝对路径。
pub fn expand(path: &Path) -> Result<PathBuf> {
    let full = match path.strip_prefix("~") {
        Ok(rest) => home()?.join(rest),
        Err(_) => path.to_path_buf(),
    };
    if full.is_absolute() {
        return Ok(full);
    }
    Err(Error::Invalid(format!("{} 必须是绝对路径或以 ~/ 开头", shown(path))))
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

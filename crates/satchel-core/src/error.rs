use crate::names::printable;
use std::{io, path::Path, path::PathBuf};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "还没有配置 Satchel。请用户本人打开 Satchel 界面，按提示选好存放路径（agent 不要代做）。\n\
         也可以由用户自己写配置文件：\n\
         1. 选一个不在任何 git 仓库里的空目录作为存放路径，例如：mkdir -p ~/satchel\n\
         2. 新建 {}，写入：\n\
         \n\
         root = \"~/satchel\"\n\
         \n\
         [permissions]\n\
         add = true\n\
         view = true\n\
         edit = true\n\
         delete = true\n\
         cross_project = false",
        .0.display()
    )]
    ConfigMissing(PathBuf),
    #[error("{0}")]
    Config(String),
    #[error("{0}")]
    BadRoot(String),
    #[error("{0}")]
    Denied(String),
    #[error("{0}")]
    NotRegistered(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Ambiguous(String),
    #[error("{0}")]
    Exists(String),
    #[error("{0}")]
    Invalid(String),
    #[error("内容已经变了，没有写入。你读到的版本是 {expected}，现在是 {actual}。请重新读取后再改")]
    Conflict { expected: String, actual: String },
    #[error("{0}")]
    Busy(String),
    #[error("{0}")]
    Corrupt(String),
    #[error("{context}：{source}")]
    Io { context: String, source: io::Error },
    #[error("索引出错：{0}。索引只是缓存，资料不受影响；可运行 satchel reindex 重建")]
    Index(#[from] rusqlite::Error),
}

impl Error {
    /// 给程序判断用的稳定代码。
    pub fn code(&self) -> &'static str {
        match self {
            Error::ConfigMissing(_) => "config_missing",
            Error::Config(_) => "config_invalid",
            Error::BadRoot(_) => "bad_root",
            Error::Denied(_) => "permission_denied",
            Error::NotRegistered(_) => "project_not_registered",
            Error::NotFound(_) => "not_found",
            Error::Ambiguous(_) => "ambiguous",
            Error::Exists(_) => "already_exists",
            Error::Invalid(_) => "invalid",
            Error::Conflict { .. } => "conflict",
            Error::Busy(_) => "busy",
            Error::Corrupt(_) => "corrupt",
            Error::Io { .. } => "io",
            Error::Index(_) => "index",
        }
    }

    /// 索引文件本身坏了，删掉重建即可。
    pub(crate) fn is_broken_index(&self) -> bool {
        use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
        matches!(self, Error::Index(rusqlite::Error::SqliteFailure(e, _))
            if matches!(e.code, DatabaseCorrupt | NotADatabase))
    }
}

pub(crate) trait IoContext<T> {
    fn at(self, action: &str, path: &Path) -> Result<T>;
}

impl<T> IoContext<T> for io::Result<T> {
    fn at(self, action: &str, path: &Path) -> Result<T> {
        let shown = || printable(&path.display().to_string());
        self.map_err(|source| Error::Io { context: format!("{action} {} 失败", shown()), source })
    }
}

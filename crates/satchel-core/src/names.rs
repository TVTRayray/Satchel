//! 客户 / 项目 / 任务 / 用途 / 文件名，以及它们在存放路径里的相对位置。

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{fmt, path::Path, str::FromStr};

pub const DEFAULT_CLIENT: &str = "个人";
pub const DEFAULT_TASK: &str = "未归类";
/// 每个客户存放跨项目资料的项目名。
pub const SHARED_PROJECT: &str = "公共";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Usage {
    #[serde(rename = "输入资料")]
    Input,
    #[serde(rename = "工作文档")]
    Document,
    #[serde(rename = "交付物")]
    Deliverable,
    #[serde(rename = "日志临时")]
    Temporary,
}

impl Usage {
    pub const ALL: [Usage; 4] = [Usage::Input, Usage::Document, Usage::Deliverable, Usage::Temporary];

    pub fn as_str(self) -> &'static str {
        match self {
            Usage::Input => "输入资料",
            Usage::Document => "工作文档",
            Usage::Deliverable => "交付物",
            Usage::Temporary => "日志临时",
        }
    }

    /// 没有指明用途时按文件类型猜。
    pub fn guess(name: &str) -> Usage {
        if is_log(name) {
            return Usage::Temporary;
        }
        match extension(name).as_str() {
            "sql" => Usage::Deliverable,
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "xlsx" | "xls" | "csv" | "docx" | "doc" | "pdf" => {
                Usage::Input
            }
            _ => Usage::Document,
        }
    }
}

impl fmt::Display for Usage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Usage {
    type Err = Error;
    fn from_str(s: &str) -> Result<Usage> {
        Usage::ALL
            .into_iter()
            .find(|u| u.as_str() == s)
            .ok_or_else(|| Error::Invalid(format!("没有用途“{s}”，只能是：输入资料、工作文档、交付物、日志临时")))
    }
}

fn extension(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
}

/// `a.log`，以及轮转产生的 `a.log.1`、`a.log.2026-12-22`、`a.log.gz`。
pub fn is_log(name: &str) -> bool {
    let name = name.to_lowercase();
    if name.ends_with(".log") {
        return true;
    }
    name.rsplit_once(".log.").is_some_and(|(_, tail)| {
        tail.split('.').all(|part| {
            matches!(part, "gz" | "xz" | "zst" | "bz2")
                || (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
        })
    })
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProjectName {
    pub client: String,
    pub name: String,
}

impl ProjectName {
    pub fn new(client: &str, name: &str) -> Result<ProjectName> {
        check_name("客户", client)?;
        check_name("项目", name)?;
        Ok(ProjectName { client: client.into(), name: name.into() })
    }
}

impl fmt::Display for ProjectName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.client, self.name)
    }
}

impl FromStr for ProjectName {
    type Err = Error;
    fn from_str(s: &str) -> Result<ProjectName> {
        let (client, name) =
            s.split_once('/').ok_or_else(|| Error::Invalid(format!("项目要写成“客户/项目”，现在是“{s}”")))?;
        ProjectName::new(client, name)
    }
}

/// 把控制字符、换行和会改变显示顺序的字符写成转义形式，用于一行一条的文字输出。
pub fn printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hidden = matches!(c, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        if c.is_control() || hidden { out.extend(c.escape_default()) } else { out.push(c) }
    }
    out
}

/// 写进提示和报错的路径。
pub(crate) fn shown(path: &Path) -> String {
    printable(&path.display().to_string())
}

/// 新建时的名称检查。点开头的名称留给 `.versions`、`.trash`、`.meta.json` 等内部用途。
pub fn check_name(what: &str, name: &str) -> Result<()> {
    let problem = if name.trim().is_empty() {
        "不能为空"
    } else if name.starts_with('.') {
        "不能以点开头（这类名称留给内部使用）"
    } else if name.contains(['/', '\\']) {
        "不能包含路径分隔符"
    } else if name.chars().any(char::is_control) {
        "不能包含控制字符"
    } else if name.trim() != name {
        "首尾不能有空格"
    } else if name.len() > 255 {
        "太长，最多 255 字节"
    } else {
        return Ok(());
    };
    Err(Error::Invalid(format!("{what}名称 {name:?} 不可用：{problem}")))
}

/// 一个文件在存放路径里的位置：`客户/项目/任务/<rest>`。
///
/// `rest` 通常是 `用途/文件名`；用户直接放进任务目录或子目录的文件也能表示。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct StorePath {
    pub project: ProjectName,
    pub task: String,
    pub rest: String,
}

impl StorePath {
    pub fn new(project: &ProjectName, task: &str, usage: Usage, name: &str) -> Result<StorePath> {
        check_name("任务", task)?;
        check_name("文件", name)?;
        Ok(StorePath { project: project.clone(), task: task.into(), rest: format!("{usage}/{name}") })
    }

    /// 解析来自 JSON 或命令行的相对路径，任何一级不安全都返回 `None`。
    pub fn parse(s: &str) -> Option<StorePath> {
        let parts: Vec<&str> = s.split('/').collect();
        let unsafe_part = |p: &&str| p.is_empty() || p.starts_with('.') || p.contains('\0');
        if parts.len() < 4 || parts.iter().any(unsafe_part) {
            return None;
        }
        Some(StorePath {
            project: ProjectName { client: parts[0].into(), name: parts[1].into() },
            task: parts[2].into(),
            rest: parts[3..].join("/"),
        })
    }

    pub fn name(&self) -> &str {
        self.rest.rsplit('/').next().unwrap_or(&self.rest)
    }

    /// 文件不在四个用途目录里时为 `None`。
    pub fn usage(&self) -> Option<Usage> {
        self.rest.split_once('/')?.0.parse().ok()
    }

    pub fn task_key(&self) -> String {
        format!("{}/{}", self.project, self.task)
    }

    /// `任务/用途/文件名`
    pub fn in_project(&self) -> String {
        format!("{}/{}", self.task, self.rest)
    }
}

impl fmt::Display for StorePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}/{}", self.project, self.task, self.rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_names() {
        for name in ["a.log", "A.LOG", "a.log.1", "a.log.2026-12-22", "a.log.2.gz"] {
            assert!(is_log(name), "{name}");
        }
        for name in ["log", "a.log.md", "a.logs", "log.txt", "a.log."] {
            assert!(!is_log(name), "{name}");
        }
    }

    #[test]
    fn printable_text_stays_on_one_line() {
        assert_eq!(printable("a\nb\t\u{1b}[31m\u{202e}中文 -.md"), "a\\nb\\t\\u{1b}[31m\\u{202e}中文 -.md");
    }

    #[test]
    fn unsafe_names_are_refused() {
        for name in
            ["", " ", ".", "..", ".versions", ".meta.json", "a/b", "a\\b", "/etc", "a\0", "a\n", " a", &"长".repeat(86)]
        {
            assert!(check_name("文件", name).is_err(), "{name:?}");
        }
        check_name("文件", "口径 说明 v1..2.md").unwrap();
    }

    #[test]
    fn unsafe_paths_do_not_parse() {
        for path in ["a/b/c", "a/b/../d", "/a/b/c/d", "a//c/d", ".trash/b/c/d", "a/b/c/工作文档/../../x"] {
            assert!(StorePath::parse(path).is_none(), "{path}");
        }
        let p = StorePath::parse("个人/satchel/设计/工作文档/子目录/a.md").unwrap();
        assert_eq!((p.usage(), p.name()), (Some(Usage::Document), "a.md"));
        assert_eq!(StorePath::parse("个人/satchel/设计/a.md").unwrap().usage(), None);
    }
}

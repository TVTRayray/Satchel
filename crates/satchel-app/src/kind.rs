//! 由文件名判断怎么预览、用什么外部软件打开。

use satchel_core::is_log;
use std::{collections::BTreeMap, path::Path, process::Command};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Markdown,
    Sql,
    Code,
    Json,
    Html,
    Log,
    Csv,
    Image,
    /// 其他文件：内容是文本就按文本显示，否则只显示文件信息。
    Other,
    /// pdf、xlsx 等，只显示文件信息，不读内容。
    External,
}

const EXTERNAL: &[&str] = &[
    "pdf", "xlsx", "xls", "xlsm", "ods", "docx", "doc", "odt", "rtf", "pptx", "ppt", "odp", "drawio", "vsdx", "zip",
    "7z", "rar", "tar", "gz", "xz", "zst", "bz2",
];

/// 扩展名和语法高亮的语言名。
const CODE: &[(&str, &str)] = &[
    ("rs", "rust"),
    ("py", "python"),
    ("sh", "bash"),
    ("bash", "bash"),
    ("zsh", "bash"),
    ("js", "javascript"),
    ("mjs", "javascript"),
    ("jsx", "javascript"),
    ("ts", "typescript"),
    ("tsx", "typescript"),
    ("vue", "html"),
    ("css", "css"),
    ("java", "java"),
    ("go", "go"),
    ("c", "c"),
    ("h", "c"),
    ("cpp", "cpp"),
    ("cc", "cpp"),
    ("hpp", "cpp"),
    ("toml", "toml"),
    ("yaml", "yaml"),
    ("yml", "yaml"),
    ("xml", "html"),
    ("svg", "html"),
];

pub fn extension(name: &str) -> String {
    Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase()
}

impl Kind {
    pub fn of(name: &str) -> Kind {
        let ext = extension(name);
        match ext.as_str() {
            "md" | "markdown" => Kind::Markdown,
            "sql" => Kind::Sql,
            "json" | "jsonl" => Kind::Json,
            "html" | "htm" => Kind::Html,
            "csv" | "tsv" => Kind::Csv,
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" => Kind::Image,
            e if EXTERNAL.contains(&e) => Kind::External,
            _ if is_log(name) => Kind::Log,
            e if CODE.iter().any(|(x, _)| *x == e) => Kind::Code,
            _ => Kind::Other,
        }
    }

    /// 配置 `[open_with]` 里的类型名。
    pub fn key(self) -> &'static str {
        match self {
            Kind::Markdown => "md",
            Kind::Sql => "sql",
            Kind::Code => "code",
            Kind::Json => "json",
            Kind::Html => "html",
            Kind::Log => "log",
            Kind::Csv => "csv",
            Kind::Image => "image",
            Kind::Other | Kind::External => "other",
        }
    }
}

/// 语法高亮用的语言名。
pub fn language(name: &str) -> &'static str {
    match Kind::of(name) {
        Kind::Markdown => "markdown",
        Kind::Sql => "sql",
        Kind::Json => "json",
        Kind::Html => "html",
        _ => CODE.iter().find(|(x, _)| *x == extension(name)).map_or("plaintext", |(_, language)| language),
    }
}

const DESKTOP_DEFAULT: &str = "xdg-open";

/// 用哪个外部软件打开。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opener {
    program: String,
    args: Vec<String>,
}

impl Opener {
    /// 先看扩展名，再看类型；都没指定时，`.sql` 用 Kate，其余交给桌面默认软件。
    pub fn of(name: &str, config: &BTreeMap<String, String>) -> Opener {
        let kind = Kind::of(name);
        let command = [extension(name).as_str(), kind.key()]
            .iter()
            .find_map(|key| config.get(*key))
            .map(String::as_str)
            .filter(|c| !c.trim().is_empty());
        // 默认软件可能是数据库客户端，打开脚本时会连上数据库。
        let command = command.unwrap_or(if kind == Kind::Sql { "kate" } else { DESKTOP_DEFAULT });
        let mut words = command.split_whitespace().map(str::to_owned);
        Opener { program: words.next().unwrap_or_default(), args: words.collect() }
    }

    pub fn label(&self) -> String {
        let name = Path::new(&self.program).file_name().and_then(|n| n.to_str()).unwrap_or(&self.program);
        match name {
            DESKTOP_DEFAULT => "用默认软件打开".into(),
            "kate" => "用 Kate 打开".into(),
            other => format!("用 {other} 打开"),
        }
    }

    pub fn run(&self, file: &Path) -> Result<(), String> {
        let child = Command::new(&self.program).args(&self.args).arg(file).spawn();
        let mut child = child.map_err(|e| {
            let hint = "可以在配置文件的 [open_with] 里换一个软件";
            match e.kind() {
                std::io::ErrorKind::NotFound => format!("没有找到 {}。{hint}", self.program),
                _ => format!("{} 启动失败：{e}。{hint}", self.program),
            }
        })?;
        // 不等它结束，但要收尸，否则会留下僵尸进程。
        std::thread::spawn(move || child.wait());
        Ok(())
    }
}

/// 在系统文件管理器中打开目录（传入文件时打开其所在目录）。
pub fn open_folder(path: &Path) -> Result<(), String> {
    let dir = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
    let child = Command::new(DESKTOP_DEFAULT).arg(dir).spawn();
    let mut child = child.map_err(|e| format!("打不开文件管理器：{e}"))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_required_type_is_recognised() {
        for (name, kind, language_name) in [
            ("说明.md", Kind::Markdown, "markdown"),
            ("配置.SQL", Kind::Sql, "sql"),
            ("a.rs", Kind::Code, "rust"),
            ("Main.java", Kind::Code, "java"),
            ("run.log", Kind::Log, "plaintext"),
            ("run.log.1", Kind::Log, "plaintext"),
            ("点位.json", Kind::Json, "json"),
            ("产量.csv", Kind::Csv, "plaintext"),
            ("截图.PNG", Kind::Image, "plaintext"),
            ("页面.html", Kind::Html, "html"),
            ("需求.pdf", Kind::External, "plaintext"),
            ("需求.xlsx", Kind::External, "plaintext"),
            ("需求.docx", Kind::External, "plaintext"),
            ("流程.drawio", Kind::External, "plaintext"),
            ("run.log.gz", Kind::External, "plaintext"),
            ("LICENSE", Kind::Other, "plaintext"),
        ] {
            assert_eq!((Kind::of(name), language(name)), (kind, language_name), "{name}");
        }
    }

    #[test]
    fn opener_prefers_extension_then_type_then_default() {
        let none = BTreeMap::new();
        assert_eq!(Opener::of("a.sql", &none).label(), "用 Kate 打开");
        assert_eq!(Opener::of("a.md", &none).label(), "用默认软件打开");
        let config = [("code", "kate -n"), ("rs", "/usr/bin/zed"), ("sql", " ")];
        let config = config.map(|(k, v)| (k.to_owned(), v.to_owned())).into();
        assert_eq!(Opener::of("a.py", &config), Opener { program: "kate".into(), args: vec!["-n".into()] });
        assert_eq!(Opener::of("a.rs", &config).label(), "用 zed 打开");
        assert_eq!(Opener::of("a.sql", &config).program, "kate", "空命令按没指定处理");
        let missing = Opener { program: "没有这个软件".into(), args: vec![] };
        assert!(missing.run(Path::new("/tmp")).unwrap_err().contains("[open_with]"));
    }
}

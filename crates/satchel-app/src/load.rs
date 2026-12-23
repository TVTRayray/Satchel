//! 后台载入：读文件、识别编码、解析。不依赖窗口，可以单独测试。

use crate::{
    csv_data::CsvData,
    edit::Original,
    kind::{Kind, language},
    picture::Picture,
};
use satchel_core::{
    FileInfo, Opened,
    text::{self, Text},
};
use similar::TextDiff;
use std::{os::unix::fs::FileExt, time::Duration};

/// 超过这个大小的文本只读开头和结尾。表格放得下的 CSV 例外，见 [`CSV_LIMIT`]。
pub const TEXT_LIMIT: u64 = 5 * 1024 * 1024;
/// 开头和结尾各读多少。
const EDGE: usize = 256 * 1024;
/// 不超过这个大小的 CSV 全部载入，表格和源码都是。48 MB 的源码不换行、不高亮，界面停顿约 0.5 秒。
pub const CSV_LIMIT: u64 = 50 * 1024 * 1024;
/// 超过这个大小的 Markdown 只显示源码，文本也默认不自动换行。
pub const SMALL_TEXT: usize = 200 * 1024;
/// 一行最多显示多少个字。
const LINE_LIMIT: usize = 10_000;
/// 省略处的标记。不含空格和常见字符，免得多算查找的匹配数。
pub const GAP: &str = "⋯⋯⋯";

/// 手动切换编码时的选项。
pub const ENCODINGS: [&str; 4] = ["UTF-8", "GBK", "Big5", "UTF-16LE"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// 空的表示自动识别。
    pub encoding: Option<&'static str>,
    /// 显示源码，不渲染 Markdown、不排成表格。
    pub source: bool,
}

pub enum Content {
    Text(TextDoc),
    Markdown(TextDoc),
    Table(CsvData),
    Picture(Picture),
    /// 不能内置预览，附上原因。
    Unavailable(String),
    /// 自动识别认为不是文本；没有 BOM 的 UTF-16 也会这样，要让用户能自己选编码。
    NotText,
}

#[derive(Debug, Default)]
pub struct TextDoc {
    pub text: String,
    pub encoding: &'static str,
    /// 有不能按这种编码解出的字节。
    pub lossy: bool,
    pub language: &'static str,
    /// 本来要排版显示，因为太大只给源码。
    pub unrendered: bool,
    /// 只读了首尾时，中间省略的字节数。
    pub omitted: u64,
    /// 因为太长而只显示开头的行数。
    pub clipped: usize,
    pub size: u64,
}

impl TextDoc {
    pub fn whole(&self) -> bool {
        self.omitted == 0 && self.clipped == 0
    }

    /// 没有全部显示时的说明。
    pub fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if self.omitted > 0 {
            notes.push(format!(
                "文件有 {}，只显示开头和结尾，中间省略了 {}。查找只覆盖显示出来的部分。",
                size(self.size),
                size(self.omitted)
            ));
        }
        if self.clipped > 0 {
            notes.push(format!(
                "有 {} 行超过 {LINE_LIMIT} 字，只显示每行的开头。查找不包括没显示的部分。",
                self.clipped
            ));
        }
        if self.unrendered {
            notes.push(format!("文档超过 {}，只显示源码。", size(SMALL_TEXT as u64)));
        }
        notes.extend(lossy_note(self.lossy, self.encoding));
        notes
    }
}

pub fn lossy_note(lossy: bool, encoding: &str) -> Option<String> {
    lossy.then(|| format!("有些字节不能按 {encoding} 解码，显示为 \u{fffd}。如果满屏乱码，可以换一种编码。"))
}

pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", b / 1024.),
        1_048_576..1_073_741_824 => format!("{:.1} MB", b / 1_048_576.),
        _ => format!("{:.2} GB", b / 1_073_741_824.),
    }
}

/// 不能在软件里改的原因；能改时为空。只看文件名和大小，内容在 [`load_original`] 里核对。
pub fn why_readonly(name: &str, size: u64) -> Option<&'static str> {
    match Kind::of(name) {
        Kind::Log => Some("日志只能查看"),
        Kind::Image | Kind::External => Some("这种文件要用外部软件修改"),
        _ if size > TEXT_LIMIT => Some("超过 5 MB 的文本要用外部软件修改"),
        _ => None,
    }
}

/// 读出全文用来编辑。不能完整、准确地读成文字的一律拒绝，否则保存时会丢内容。
pub fn load_original(file: &FileInfo, mut opened: Opened) -> Result<Original, String> {
    if let Some(why) = why_readonly(&file.name, opened.size) {
        return Err(format!("{why}。"));
    }
    let (bytes, revision) = opened.bytes().map_err(|e| e.to_string())?;
    let bom = bytes.starts_with("\u{feff}".as_bytes());
    let text = decode(&bytes, None, false).filter(|t| t.encoding == "UTF-8" && !t.lossy);
    let Some(mut text) = text.map(|t| t.content) else {
        return Err("只能修改 UTF-8 编码的文本，请用外部软件修改。".into());
    };
    if clip_lines(&mut text) > 0 {
        return Err(format!("有超过 {LINE_LIMIT} 字的行，请用外部软件修改。"));
    }
    Ok(Original::new(text, bom, revision))
}

/// 在后台线程执行。`opened` 已经打开，之后文件被改名或删除也读得完。
pub fn load(file: &FileInfo, opened: Opened, options: &Options) -> Result<Content, String> {
    if opened.size == 0 {
        return Ok(Content::Unavailable("这个文件是空的。".into()));
    }
    let kind = Kind::of(&file.name);
    match kind {
        Kind::External => Ok(Content::Unavailable("这种文件不在软件里预览。".into())),
        Kind::Image => Picture::decode(opened.handle)
            .map(Content::Picture)
            .or_else(|reason| Ok(Content::Unavailable(format!("图片打不开：{reason}。")))),
        Kind::Csv if opened.size <= CSV_LIMIT && !options.source => load_table(file, opened, options),
        _ => {
            let Some(mut doc) = load_text(file, opened, options)? else {
                return Ok(Content::NotText);
            };
            let wanted = kind == Kind::Markdown && !options.source && doc.whole();
            let render = wanted && doc.text.len() <= SMALL_TEXT;
            doc.unrendered = wanted && !render;
            Ok(if render { Content::Markdown(doc) } else { Content::Text(doc) })
        }
    }
}

fn decode(bytes: &[u8], encoding: Option<&str>, cut: bool) -> Option<Text> {
    let mut text = match encoding {
        Some(label) => text::decode_as(bytes, label)?,
        None => text::decode(bytes, cut)?,
    };
    if encoding.is_some() && text.content.starts_with('\u{feff}') {
        text.content.remove(0);
    }
    Some(text)
}

fn load_table(file: &FileInfo, mut opened: Opened, options: &Options) -> Result<Content, String> {
    let (bytes, _) = opened.bytes().map_err(|e| e.to_string())?;
    let Some(text) = decode(&bytes, options.encoding, false) else {
        return Ok(Content::NotText);
    };
    drop(bytes);
    let delimiter = if file.name.to_lowercase().ends_with(".tsv") { b'\t' } else { b',' };
    CsvData::parse(&text, delimiter).map(Content::Table)
}

fn load_text(file: &FileInfo, mut opened: Opened, options: &Options) -> Result<Option<TextDoc>, String> {
    let mut doc = TextDoc { size: opened.size, language: language(&file.name), ..TextDoc::default() };
    // 表格放得下的 CSV，源码也要能全部看到、查到。
    let limit = if Kind::of(&file.name) == Kind::Csv { CSV_LIMIT } else { TEXT_LIMIT };
    if opened.size <= limit {
        let (bytes, _) = opened.bytes().map_err(|e| e.to_string())?;
        let Some(text) = decode(&bytes, options.encoding, false) else { return Ok(None) };
        (doc.text, doc.encoding, doc.lossy) = (text.content, text.encoding, text.lossy);
        if opened.size > TEXT_LIMIT {
            // 语法分析要占好几倍的内存和时间。
            doc.language = "plaintext";
        }
    } else if !load_edges(&opened, options, &mut doc)? {
        return Ok(None);
    }
    doc.clipped = clip_lines(&mut doc.text);
    Ok(Some(doc))
}

/// 只读首尾。在换行处切开；整块都没有换行时按字节切，去掉切坏的那个字。
fn load_edges(opened: &Opened, options: &Options, doc: &mut TextDoc) -> Result<bool, String> {
    let read = |at: u64| {
        let mut bytes = vec![0; EDGE];
        opened.handle.read_exact_at(&mut bytes, at).map(|()| bytes).map_err(|e| format!("读取失败：{e}"))
    };
    let Some(head) = decode(&read(0)?, options.encoding, true) else { return Ok(false) };
    // 偶数位置，UTF-16 不会错开半个字。
    let from = (opened.size - EDGE as u64) & !1;
    // 尾部单独看可能认成别的编码，沿用开头的。
    let Some(tail) = decode(&read(from)?, Some(head.encoding), true) else { return Ok(false) };

    let mut start = head.content.as_str();
    start = start.rfind('\n').map_or(start.trim_end_matches('\u{fffd}'), |i| &start[..=i]);
    let mut end = tail.content.as_str();
    end = end.find('\n').map_or(end.trim_start_matches('\u{fffd}'), |i| &end[i + 1..]);

    let gap_line = if start.ends_with('\n') { "" } else { "\n" };
    doc.text = format!("{start}{gap_line}{GAP}\n{end}");
    doc.encoding = head.encoding;
    doc.lossy = start.contains('\u{fffd}') || end.contains('\u{fffd}');
    doc.omitted = opened.size - 2 * EDGE as u64;
    // 从中间切开的内容无法正确分析语法。
    doc.language = "plaintext";
    Ok(true)
}

/// 截断过长的行，返回截断了几行。编辑器排一行要一次算完，行太长会卡住。
fn clip_lines(text: &mut String) -> usize {
    // 字节数不超过上限的行，字数一定不超过。
    if text.split('\n').all(|line| line.len() <= LINE_LIMIT) {
        return 0;
    }
    let mut out = String::with_capacity(text.len().min(4 * SMALL_TEXT));
    let mut clipped = 0;
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        match line.char_indices().nth(LINE_LIMIT) {
            Some((end, _)) => {
                out.push_str(&line[..end]);
                out.push_str(GAP);
                clipped += 1;
            }
            None => out.push_str(line),
        }
    }
    *text = out;
    clipped
}

/// 旧版本与当前内容的差别。
#[derive(Debug, PartialEq, Eq)]
pub enum Comparison {
    /// 统一格式的补丁。
    /// 差别，以及没有标在里面的变化。
    Patch(String, Option<&'static str>),
    /// 没有可显示的差别，或者不能对比，附上说明。
    Note(&'static str),
}

/// 在后台线程执行。`old` 和 `new` 是两份内容的字节。
pub fn compare(old: &[u8], new: &[u8]) -> Comparison {
    const TOO_LONG: Duration = Duration::from_secs(3);
    if old == new {
        return Comparison::Note("与当前内容相同。");
    }
    let (Some(old), Some(new)) = (decode(old, None, false), decode(new, None, false)) else {
        return Comparison::Note("不是文本，不能对比。可以用外部软件打开这一版。");
    };
    let clip = |text: Text| {
        let mut text = text.content;
        clip_lines(&mut text);
        text
    };
    let (old, new) = (clip(old), clip(new));
    if old == new {
        return Comparison::Note("显示出来的文字相同，差别在编码或没显示的部分。");
    }
    // 只比文字：换了换行符时，不必把每一行都标成改动。
    let ends = old.contains("\r\n") != new.contains("\r\n");
    let plain = |text: String| {
        let mut text = text.replace("\r\n", "\n");
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text
    };
    let (old, new) = (plain(old), plain(new));
    if old == new {
        return Comparison::Note("文字相同，只有换行符不同。");
    }
    // 差别太多时到点就停，结果仍然正确，只是不够精简。
    let diff = TextDiff::configure().timeout(TOO_LONG).diff_lines(&old, &new);
    let patch = diff.unified_diff().context_radius(3).header("a/file", "b/file").to_string();
    Comparison::Patch(patch, ends.then_some("换行符也变了，下面没有标出。"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;
    use std::{fs, path::PathBuf};
    use tempfile::TempDir;

    fn load_bytes(name: &str, bytes: &[u8], options: &Options) -> Content {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        let file = info(name, path);
        let handle = fs::File::open(&file.path).unwrap();
        let size = handle.metadata().unwrap().len();
        load(&file, Opened { file: file.clone(), handle, size }, options).unwrap()
    }

    fn info(name: &str, path: PathBuf) -> FileInfo {
        FileInfo {
            id: "a".into(),
            client: "甲方".into(),
            project: "报表".into(),
            task: "日报".into(),
            usage: None,
            name: name.into(),
            path,
            tags: vec![],
            source: "Claude".into(),
            added_at: Timestamp::UNIX_EPOCH,
            changed_at: Timestamp::UNIX_EPOCH,
            changed_by: "Claude".into(),
            size: 0,
            revision: String::new(),
            keeps_versions: true,
        }
    }

    fn text(content: Content) -> TextDoc {
        match content {
            Content::Text(doc) => doc,
            Content::Markdown(_) => panic!("渲染了 Markdown"),
            Content::Table(_) => panic!("排成了表格"),
            Content::Picture(_) => panic!("是图片"),
            Content::Unavailable(why) => panic!("{why}"),
            Content::NotText => panic!("没认出是文本"),
        }
    }

    fn auto() -> Options {
        Options::default()
    }

    #[test]
    fn large_text_shows_both_ends() {
        let line = "2026-12-22 08:00:01 INFO 重算\n";
        let bytes = line.repeat(TEXT_LIMIT as usize / line.len() + 1000);
        let doc = text(load_bytes("a.log", bytes.as_bytes(), &auto()));
        assert_eq!(doc.omitted, bytes.len() as u64 - 2 * EDGE as u64);
        assert!(!doc.lossy && !doc.whole());
        assert!(doc.text.lines().all(|l| l == GAP || format!("{l}\n") == line), "在换行处切开");
        assert_eq!(doc.text.matches(GAP).count(), 1);
        assert!(doc.notes()[0].contains("查找只覆盖"));

        // GBK 和没有换行的文件也不能从半个字开始。
        let gbk: Vec<u8> = b"\xd6\xd8\xcb\xe3\n".repeat(TEXT_LIMIT as usize / 5 + 100);
        let doc = text(load_bytes("a.log", &gbk, &auto()));
        assert_eq!((doc.encoding, doc.lossy), ("GBK", false));
        assert!(doc.text.lines().all(|l| l == GAP || l == "重算"));
        let one = text(load_bytes("a.log", "重算".repeat(1_000_000).as_bytes(), &auto()));
        assert!(!one.lossy && one.clipped == 2);
    }

    #[test]
    fn exactly_at_the_limit_is_read_in_full() {
        let doc = text(load_bytes("a.txt", &vec![b'\n'; TEXT_LIMIT as usize], &auto()));
        assert_eq!((doc.omitted, doc.text.len()), (0, TEXT_LIMIT as usize));
        let doc = text(load_bytes("a.txt", &vec![b'\n'; TEXT_LIMIT as usize + 1], &auto()));
        assert!(doc.omitted > 0);
    }

    #[test]
    fn csv_source_is_complete_up_to_the_table_limit() {
        let row = "2026-12-22,测试站点,398.2\n";
        let bytes = row.repeat(TEXT_LIMIT as usize / row.len() + 1000);
        let source = Options { source: true, ..auto() };
        let doc = text(load_bytes("a.csv", bytes.as_bytes(), &source));
        assert!(doc.whole() && doc.text == bytes && doc.notes().is_empty());
        assert_eq!(doc.language, "plaintext");
        // 太大放不进表格的，才只看首尾。
        let doc = text(load_bytes("a.csv", &vec![b'\n'; CSV_LIMIT as usize + 1], &auto()));
        assert!(doc.omitted > 0 && doc.notes()[0].contains("查找只覆盖"));
    }

    #[test]
    fn long_lines_are_cut_and_announced() {
        let json = format!("短\n{}\n尾", "换".repeat(LINE_LIMIT + 5));
        let doc = text(load_bytes("a.json", json.as_bytes(), &auto()));
        assert_eq!((doc.clipped, doc.language), (1, "json"));
        assert_eq!(doc.text.matches('换').count(), LINE_LIMIT);
        assert!(doc.text.starts_with("短\n") && doc.text.ends_with("\n尾"));
        assert!(doc.notes()[0].contains("有 1 行"));
        let exact = "a".repeat(LINE_LIMIT);
        assert!(text(load_bytes("a.txt", exact.as_bytes(), &auto())).whole());
    }

    #[test]
    fn markdown_is_rendered_only_when_small() {
        assert!(matches!(load_bytes("a.md", b"# x", &auto()), Content::Markdown(_)));
        let source = Options { source: true, ..auto() };
        assert_eq!(text(load_bytes("a.md", b"# x", &source)).language, "markdown");
        let big = "# x\n".repeat(SMALL_TEXT / 4 + 1);
        let doc = text(load_bytes("a.md", big.as_bytes(), &auto()));
        assert!(doc.text.len() == big.len() && doc.notes()[0].contains("只显示源码"));
    }

    #[test]
    fn encoding_can_be_forced() {
        let gbk = b"\xd6\xd8\xcb\xe3";
        assert_eq!(text(load_bytes("a.txt", gbk, &auto())).text, "重算");
        let forced = text(load_bytes("a.txt", gbk, &Options { encoding: Some("UTF-8"), ..auto() }));
        assert!(forced.lossy && forced.notes()[0].contains("UTF-8"));
        for label in ENCODINGS {
            assert!(text::decode_as(b"", label).is_some_and(|t| t.encoding == label), "{label}");
        }
    }

    #[test]
    fn other_files_show_a_reason() {
        for (name, bytes) in [("a.pdf", &b"%PDF"[..]), ("a.png", b"not an image"), ("空.md", b"")] {
            assert!(matches!(load_bytes(name, bytes, &auto()), Content::Unavailable(_)), "{name}");
        }
        assert!(matches!(load_bytes("a.bin", b"\0\x01\x02", &auto()), Content::NotText));
        let html = text(load_bytes("a.html", b"<script>alert(1)</script>", &auto()));
        assert_eq!((html.text.as_str(), html.language), ("<script>alert(1)</script>", "html"));
        // 没有扩展名的文本照样能看。
        assert_eq!(text(load_bytes("LICENSE", b"MIT", &auto())).text, "MIT");
    }

    #[test]
    fn comparison_marks_only_changed_words() {
        let patch = |old: &str, new: &str| match compare(old.as_bytes(), new.as_bytes()) {
            Comparison::Patch(patch, aside) => (patch.lines().skip(3).collect::<Vec<_>>().join("|"), aside.is_some()),
            Comparison::Note(text) => (text.into(), false),
        };
        assert_eq!(patch("a\r\nb\r\n", "a\nc\n"), (" a|-b|+c".into(), true));
        // 末尾没有换行，不算那一行改过。
        assert_eq!(patch("a", "a\nb"), (" a|+b".into(), false));
        assert_eq!(patch("", "a"), ("+a".into(), false));
        for (old, new) in [("a\r\nb", "a\nb"), ("a", "a\n")] {
            assert_eq!(patch(old, new).0, "文字相同，只有换行符不同。");
        }
    }
}

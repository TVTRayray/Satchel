//! 页内编辑的文字处理：没改过的地方逐字节保持原样。不依赖窗口，可以单独测试。

use std::borrow::Cow;

/// 开始编辑时文件的样子。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Original {
    /// 编辑器里的初始文字，不含 BOM。
    pub text: String,
    pub bom: bool,
    /// 这份内容的哈希，保存时用来确认没有被别人改过。
    pub revision: String,
    ends: Ends,
}

/// 原文用哪种换行。编辑器里回车只产生 `\n`，粘贴的内容带着自己的换行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ends {
    Lf,
    Crlf,
    /// 两种都有，看不出新行该用哪种，都照编辑器里的样子写。
    Mixed,
}

impl Original {
    pub fn new(text: String, bom: bool, revision: String) -> Original {
        let all = memchr::memchr_iter(b'\n', text.as_bytes()).count();
        let crlf = memchr::memmem::find_iter(text.as_bytes(), "\r\n").count();
        let ends = match crlf {
            0 => Ends::Lf,
            n if n == all => Ends::Crlf,
            _ => Ends::Mixed,
        };
        Original { text, bom, revision, ends }
    }

    /// 编辑后要写进文件的字节；与原来相同时返回 `None`。
    pub fn changed(&self, edited: &str) -> Option<Vec<u8>> {
        let text: Cow<str> = match self.ends {
            _ if edited == self.text => return None,
            Ends::Mixed => edited.into(),
            Ends::Lf => edited.replace("\r\n", "\n").into(),
            Ends::Crlf => edited.replace("\r\n", "\n").replace('\n', "\r\n").into(),
        };
        (text != self.text).then(|| self.encode(&text))
    }

    /// 没有改过的样子。
    pub fn bytes(&self) -> Vec<u8> {
        self.encode(&self.text)
    }

    fn encode(&self, text: &str) -> Vec<u8> {
        let bom: &[u8] = if self.bom { "\u{feff}".as_bytes() } else { b"" };
        [bom, text.as_bytes()].concat()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untouched_bytes_stay_the_same() {
        let save = |before: &str, after: &str| {
            let bytes = Original::new(before.into(), false, String::new()).changed(after);
            bytes.map(|b| String::from_utf8(b).unwrap())
        };
        let some = |text: &str| Some(text.to_owned());
        assert_eq!(save("a\r\nb\r\n", "a\r\nx\nb\r\n"), some("a\r\nx\r\nb\r\n"));
        assert_eq!(save("a\nb\n", "a\nx\r\ny\nb\n"), some("a\nx\ny\nb\n"));
        assert_eq!(save("a\r\nb\nc", "a\r\nb\nd"), some("a\r\nb\nd"));
        assert_eq!(save("a", "a\nb"), some("a\nb"));
        assert_eq!(save("", "a"), some("a"));
        // 单独的 \r 不是换行，不动它。
        assert_eq!(save("a\rb\n", "a\rc\n"), some("a\rc\n"));
        // 删掉再敲回来，不算改动。
        assert_eq!(save("a\r\nb", "a\nb"), None);
        assert_eq!(save("a\r\nb\n", "a\r\nb\n"), None);
    }

    #[test]
    fn the_byte_order_mark_is_kept() {
        let original = Original::new("a".into(), true, String::new());
        assert_eq!(original.changed("b").unwrap(), b"\xef\xbb\xbfb");
        assert_eq!(original.changed("a"), None);
    }
}

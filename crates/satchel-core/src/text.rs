//! 文本识别与解码：UTF-8、GBK，以及带 BOM 的 UTF-16。

use encoding_rs::{Encoding, GBK, UTF_8};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    pub content: String,
    pub encoding: &'static str,
    /// 有无法解码的字节，已替换成 U+FFFD。
    pub lossy: bool,
}

/// 自动识别编码；不是文本时返回 `None`。`cut` 表示末尾可能截断在一个字符中间。
///
/// 只在 UTF-8 和 GBK 之间选：通用的猜测库会把很短的 GBK 文本认成西文编码。
pub fn decode(bytes: &[u8], cut: bool) -> Option<Text> {
    if let Some((encoding, bom)) = Encoding::for_bom(bytes) {
        return Some(decode_with(&bytes[bom..], encoding));
    }
    if bytes.contains(&0) || bytes.starts_with(b"%PDF-") {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => return plausible(Text { content: text.into(), encoding: "UTF-8", lossy: false }),
        Err(e) if cut && e.error_len().is_none() => {
            let text = String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned();
            return plausible(Text { content: text, encoding: "UTF-8", lossy: false });
        }
        Err(_) => {}
    }
    let (utf8, gbk) = (decode_with(bytes, UTF_8), decode_with(bytes, GBK));
    plausible(if bad_chars(&utf8.content) < bad_chars(&gbk.content) { utf8 } else { gbk })
}

/// 识别错时由用户指定编码，例如 `gbk`、`utf-8`、`big5`。编码名不认识时返回 `None`。
pub fn decode_as(bytes: &[u8], label: &str) -> Option<Text> {
    Some(decode_with(bytes, Encoding::for_label(label.as_bytes())?))
}

fn decode_with(bytes: &[u8], encoding: &'static Encoding) -> Text {
    let (content, lossy) = encoding.decode_without_bom_handling(bytes);
    Text { content: content.into_owned(), encoding: encoding.name(), lossy }
}

fn bad_chars(text: &str) -> usize {
    text.chars().filter(|&c| c == '\u{fffd}' || (c.is_control() && !"\t\n\r\u{c}\u{1b}\u{8}".contains(c))).count()
}

/// 坏字符超过 5% 就当作二进制；日志里偶尔夹几个坏字节仍算文本。
fn plausible(text: Text) -> Option<Text> {
    (bad_chars(&text.content) * 20 <= text.content.chars().count()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_gbk_is_recognised() {
        for s in ["是,否\n", "日期\n", "编号,名称\n1,2\n", "客户,金额\n张三,5\n"] {
            let text = decode(&GBK.encode(s).0, false).unwrap();
            assert_eq!((text.content.as_str(), text.encoding, text.lossy), (s, "GBK", false));
        }
        assert_eq!(decode("编号".as_bytes(), false).unwrap().encoding, "UTF-8");
    }

    #[test]
    fn cut_in_the_middle_of_a_character() {
        let text = decode(&"编号名称".as_bytes()[..11], true).unwrap();
        assert_eq!((text.content.as_str(), text.encoding), ("编号名", "UTF-8"));
    }

    #[test]
    fn slightly_damaged_text_keeps_its_encoding() {
        let mut bytes = "重算任务完成，用时 946 秒\n".repeat(20).into_bytes();
        bytes.insert(30, 0xff);
        let text = decode(&bytes, false).unwrap();
        assert_eq!((text.encoding, text.lossy), ("UTF-8", true));
    }

    #[test]
    fn binary_is_not_text() {
        assert!(decode(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", false).is_none());
        assert!(decode(b"%PDF-1.7\n", false).is_none());
        let noise: Vec<u8> = (0..4000u32).map(|i| ((i.wrapping_mul(2654435761) >> 13) % 255 + 1) as u8).collect();
        assert!(decode(&noise, false).is_none());
        assert_eq!(decode(b"", false).unwrap().content, "");
    }

    #[test]
    fn utf16_with_bom_and_manual_choice() {
        assert_eq!(decode(b"\xff\xfe\x2d\x4e", false).unwrap().content, "中");
        assert_eq!(decode_as(&GBK.encode("中文").0, "gbk").unwrap().content, "中文");
        assert!(decode_as(b"", "没有").is_none());
    }
}

//! 文件内查找的匹配规则：不分大小写只对 ASCII 生效，匹配互不重叠，与 `grep -oi` 的计数一致。
//!
//! 编辑器自带的查找也是这个规则，表格和渲染后的 Markdown 用这里的实现。

/// 依次给出每处匹配的起点。
pub fn matches<'a>(text: &'a [u8], query: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    let mut from = 0;
    std::iter::from_fn(move || {
        let (&first, rest) = query.split_first()?;
        loop {
            let hay = text.get(from..)?;
            let at = from + memchr::memchr2(first.to_ascii_lowercase(), first.to_ascii_uppercase(), hay)?;
            if text.get(at + 1..at + query.len())?.eq_ignore_ascii_case(rest) {
                from = at + query.len();
                return Some(at);
            }
            from = at + 1;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str, query: &str) -> Vec<usize> {
        matches(text.as_bytes(), query.as_bytes()).collect()
    }

    #[test]
    fn counts_like_grep() {
        assert_eq!(at("aAaa", "aa"), [0, 2]);
        assert_eq!(at("abcABC", "bC"), [1, 4]);
        assert_eq!(at("换秤，已换秤", "换秤"), [0, 12]);
        assert_eq!(at("aab", "ab"), [1]);
        assert_eq!(at("abc", ""), [0; 0]);
        assert_eq!(at("ab", "abc"), [0; 0]);
    }
}

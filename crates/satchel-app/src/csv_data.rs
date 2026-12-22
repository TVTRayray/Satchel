//! CSV 内容：全部单元格放在一个字符串里，用偏移取值，几百万个单元格也不会各占一次分配。

use crate::find;
use satchel_core::text::Text;

pub struct CsvData {
    pub columns: usize,
    pub encoding: &'static str,
    pub lossy: bool,
    data: String,
    /// 每个单元格的结束偏移，按行连续存放。
    ends: Vec<u32>,
    /// 每行首个单元格在 `ends` 里的下标，末尾多一个。第 0 行是表头。
    rows: Vec<u32>,
}

/// 一处匹配：行（0 是表头）和列。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellMatch {
    pub row: usize,
    pub column: usize,
}

impl CsvData {
    pub fn parse(text: &Text, delimiter: u8) -> Result<CsvData, String> {
        let mut reader = csv::ReaderBuilder::new()
            .flexible(true)
            .has_headers(false)
            .delimiter(delimiter)
            .from_reader(text.content.as_bytes());
        let mut table = CsvData {
            columns: 0,
            encoding: text.encoding,
            lossy: text.lossy,
            data: String::new(),
            ends: Vec::new(),
            rows: vec![0],
        };
        let mut data = Vec::with_capacity(text.content.len());
        let mut record = csv::ByteRecord::new();
        while reader.read_byte_record(&mut record).map_err(|e| format!("CSV 解析失败：{e}"))? {
            for field in &record {
                data.extend_from_slice(field);
                table.ends.push(data.len() as u32);
            }
            table.rows.push(table.ends.len() as u32);
            table.columns = table.columns.max(record.len());
        }
        // 只在分隔符和引号处切开，仍是合法的 UTF-8；整体查一次比逐行查快。
        table.data = String::from_utf8(data).map_err(|e| format!("CSV 解析失败：{e}"))?;
        Ok(table)
    }

    /// 表头之外有多少行。
    pub fn body_rows(&self) -> usize {
        self.rows.len().saturating_sub(2)
    }

    /// `row` 从 0 起，0 是表头。行里没有这一列时是空的。
    pub fn cell(&self, row: usize, column: usize) -> &str {
        let (Some(&first), Some(&next)) = (self.rows.get(row), self.rows.get(row + 1)) else { return "" };
        let i = first as usize + column;
        if i >= next as usize { "" } else { &self.data[self.start(i)..self.ends[i] as usize] }
    }

    fn start(&self, cell: usize) -> usize {
        if cell == 0 { 0 } else { self.ends[cell - 1] as usize }
    }

    /// 逐格查找，返回每处匹配在内容里的位置。一格里有两处就算两处。
    pub fn find(&self, query: &str) -> Vec<u32> {
        let mut found = Vec::new();
        for (i, &end) in self.ends.iter().enumerate() {
            let start = self.start(i);
            let cell = &self.data.as_bytes()[start..end as usize];
            found.extend(find::matches(cell, query.as_bytes()).map(|at| (start + at) as u32));
        }
        found
    }

    /// `find` 给出的位置在哪一格。
    pub fn locate(&self, at: u32) -> CellMatch {
        let cell = self.ends.partition_point(|&end| end <= at) as u32;
        let row = self.rows.partition_point(|&first| first <= cell) - 1;
        CellMatch { row, column: (cell - self.rows[row]) as usize }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str, delimiter: u8) -> CsvData {
        CsvData::parse(&Text { content: text.into(), encoding: "UTF-8", lossy: false }, delimiter).unwrap()
    }

    #[test]
    fn uneven_rows_and_quotes() {
        let t = parse("日期,焦炉\n12-15,\"1号,换秤\",多出一列\n\n12-16\n", b',');
        assert_eq!((t.body_rows(), t.columns), (2, 3));
        assert_eq!((t.cell(0, 1), t.cell(1, 1), t.cell(1, 2)), ("焦炉", "1号,换秤", "多出一列"));
        assert_eq!((t.cell(2, 0), t.cell(2, 1), t.cell(9, 0)), ("12-16", "", ""));
        assert_eq!(parse("a\tb\n1\t2\n", b'\t').cell(1, 1), "2");
    }

    #[test]
    fn empty_files_have_no_rows() {
        let t = parse("", b',');
        assert_eq!((t.body_rows(), t.columns, t.cell(0, 0)), (0, 0, ""));
        assert_eq!(parse("只有表头\n", b',').body_rows(), 0);
    }

    #[test]
    fn matches_are_counted_per_cell_and_located() {
        let t = parse("ab,x\n,abAB\na,b\n", b',');
        let found = t.find("ab");
        let cells: Vec<_> = found.iter().map(|&at| t.locate(at)).map(|m| (m.row, m.column)).collect();
        // 相邻两格的 a 和 b 不能连成一处。
        assert_eq!(cells, [(0, 0), (1, 1), (1, 1)]);
        assert!(t.find("").is_empty());
    }
}

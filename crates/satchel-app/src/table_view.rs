//! 表格显示。只渲染看得见的行和列，几百万个单元格也不慢。

use crate::{
    csv_data::{CellMatch, CsvData},
    theme::colors,
    widgets::marked,
};
use gpui_kit::{
    App, Context, IntoElement, Pixels, SharedString, Window,
    component::table::{Column, TableDelegate, TableState},
    div,
    prelude::*,
    px,
};
use std::sync::Arc;

const CELL_LIMIT: usize = 200;

pub struct Sheet {
    pub data: Arc<CsvData>,
    widths: Vec<Pixels>,
    /// 正在查找的词，显示时标记出来。
    pub query: String,
    pub current: Option<CellMatch>,
}

impl Sheet {
    pub fn new(data: Arc<CsvData>) -> Sheet {
        Sheet { widths: widths(&data), data, query: String::new(), current: None }
    }

    fn text(&self, row: usize, column: usize) -> SharedString {
        let cell = self.data.cell(row, column);
        // 单元格只显示一行，太长的截断。
        match cell.char_indices().nth(CELL_LIMIT) {
            Some((end, _)) => format!("{}…", &cell[..end]).into(),
            None => cell.to_owned().into(),
        }
    }

    fn cell(&self, row: usize, column: usize, cx: &App) -> impl IntoElement {
        let current = self.current == Some(CellMatch { row, column });
        let c = colors(cx);
        let terms = if self.query.is_empty() { &[][..] } else { std::slice::from_ref(&self.query) };
        div()
            .size_full()
            .overflow_hidden()
            .when(current, |d| d.border_2().border_color(c.accent))
            .child(marked(self.text(row, column).replace(['\n', '\r'], " "), terms, cx))
    }
}

/// 按开头一些行的内容估列宽：中文按两个字符算。
fn widths(data: &CsvData) -> Vec<Pixels> {
    const SAMPLE: usize = 200;
    let shown = |text: &str| text.chars().take(60).map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<usize>();
    (0..data.columns)
        .map(|column| {
            let widest = (0..data.body_rows().min(SAMPLE) + 1).map(|row| shown(data.cell(row, column))).max();
            px((widest.unwrap_or(0) as f32 * 8. + 20.).clamp(56., 360.))
        })
        .collect()
}

impl TableDelegate for Sheet {
    fn columns_count(&self, _: &App) -> usize {
        self.data.columns + 1
    }

    fn rows_count(&self, _: &App) -> usize {
        self.data.body_rows()
    }

    fn column(&self, i: usize, _: &App) -> Column {
        if i == 0 {
            // 行号，横向滚动时不动。
            let digits = self.data.body_rows().max(1).ilog10() + 1;
            return Column::new("#", "")
                .width(px((digits as f32 * 8. + 20.).max(40.)))
                .fixed_left()
                .movable(false)
                .resizable(false)
                .selectable(false);
        }
        Column::new(SharedString::from(format!("c{i}")), self.text(0, i - 1)).width(self.widths[i - 1]).movable(false)
    }

    fn render_th(&mut self, i: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        if i == 0 { div().into_any_element() } else { self.cell(0, i - 1, cx).into_any_element() }
    }

    fn render_td(
        &mut self,
        row: usize,
        i: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        if i == 0 {
            let number = SharedString::from((row + 1).to_string());
            return div().text_color(colors(cx).muted).child(number).into_any_element();
        }
        self.cell(row + 1, i - 1, cx).into_any_element()
    }

    fn cell_text(&self, row: usize, i: usize, _: &App) -> String {
        if i == 0 { (row + 1).to_string() } else { self.data.cell(row + 1, i - 1).to_owned() }
    }

    fn cell_label(&self, row: usize, i: usize, cx: &App) -> Option<SharedString> {
        Some(self.cell_text(row, i, cx).into())
    }

    fn render_empty(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        div().p(px(14.)).text_color(colors(cx).muted).child("表格里没有数据行")
    }
}

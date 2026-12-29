//! 几处共用的小部件。

use crate::theme::{bold, colors};
use gpui_kit::{
    AnyElement, App, BorderStyle, BoxShadow, ElementId, FocusHandle, FontWeight, HighlightStyle, IntoElement,
    SharedString, Styled, StyledText, Window, canvas,
    component::{
        Icon, Selectable as _,
        button::{Button, ButtonVariants as _},
    },
    div, outline,
    prelude::*,
    px,
};
use std::ops::Range;

#[cfg(test)]
pub use gpui_kit::test::TestSupportExt as Probe;

/// 测试里按编号查找元素用；正式程序里什么也不做。
#[cfg(not(test))]
pub trait Probe: Sized {
    fn test_support(self) -> Self {
        self
    }
}
#[cfg(not(test))]
impl<T> Probe for T {}

/// 键盘焦点所在处的内描边。
pub fn focus_frame(cx: &App) -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(0.), colors(cx).ink).spread_radius(px(2.)).inset()]
}

/// 大块区域的焦点框，放在最后一个子元素：画在内容上面，不会被选中行之类盖住。
pub fn focus_ring(handle: &FocusHandle) -> impl IntoElement + use<> {
    let handle = handle.clone();
    let paint = move |bounds, _, window: &mut Window, cx: &mut App| {
        if window.last_input_was_keyboard() && handle.contains_focused(window, cx) {
            let ring = outline(bounds, colors(cx).ink, BorderStyle::Solid);
            window.paint_quad(ring.border_widths(px(2.)));
        }
    };
    canvas(|_, _, _| (), paint).absolute().inset_0().size_full()
}

/// 有边框的按钮。
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id).label(label).outline().h(px(32.)).px(px(12.)).text_size(px(15.))
}

/// 标签行右侧的文字按钮；`on` 表示已打开。
pub fn tool(id: impl Into<ElementId>, label: impl Into<SharedString>, on: Option<bool>) -> Button {
    let pressed = on.unwrap_or(false);
    Button::new(id)
        .label(label)
        .ghost()
        .h(px(28.))
        .px(px(6.))
        .text_size(px(15.))
        .when_some(on, |b, on| b.toggled(on).selected(on))
        .font_weight(if pressed { bold() } else { FontWeight::NORMAL })
}

/// 标签页的一个标签。调用者自己加点击。
pub fn tab(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
    cx: &App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let c = colors(cx);
    let label = label.into();
    let frame = focus_frame(cx);
    div()
        .id(id)
        .role(gpui_kit::Role::Tab)
        .aria_label(label.clone())
        .aria_selected(on)
        .tab_index(0)
        .flex_none()
        .h(px(34.))
        .flex()
        .items_center()
        .whitespace_nowrap()
        .cursor_pointer()
        .border_b_2()
        .border_color(if on { c.ink } else { gpui_kit::transparent_black() })
        .text_color(if on { c.ink } else { c.muted })
        .font_weight(if on { bold() } else { FontWeight::NORMAL })
        .focus_visible(|s| s.shadow(frame))
        .child(label)
}

/// 整页的标题。
pub fn heading(text: impl Into<SharedString>) -> gpui_kit::Div {
    div().text_size(px(18.)).line_height(px(24.)).font_weight(bold()).child(text.into())
}

/// 直角冷灰分区卡片容器。
pub fn card(cx: &App) -> gpui_kit::Div {
    let c = colors(cx);
    div().bg(c.card).border_1().border_color(c.line).p(px(16.)).flex().flex_col().gap(px(10.))
}

/// 精致键帽（无圆角，带底边立体感）。
pub fn kbd(text: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    let c = colors(cx);
    div()
        .px(px(6.))
        .py(px(1.))
        .bg(c.card)
        .border_1()
        .border_b_2()
        .border_color(c.strong_line)
        .font_family(gpui_kit::component::Theme::global(cx).mono_font_family.clone())
        .text_size(px(11.))
        .line_height(px(16.))
        .text_color(c.muted)
        .child(text.into())
}

/// 紧凑直角标签/计数徽章。
pub fn badge(text: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    let c = colors(cx);
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .bg(c.band)
        .border_1()
        .border_color(c.line)
        .text_size(px(11.))
        .line_height(px(15.))
        .text_color(c.muted)
        .child(text.into())
}

/// 空的时候居中显示的说明。
pub fn blank(title: impl Into<SharedString>, hint: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    let c = colors(cx);
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(6.))
        .px(px(24.))
        .py(px(52.))
        .text_center()
        .child(div().font_weight(bold()).text_color(c.ink).child(title.into()))
        .child(div().text_size(crate::theme::SMALL).text_color(c.muted).child(hint.into()))
}

pub fn icon(name: impl Into<Icon>, cx: &App) -> Icon {
    name.into().size(px(16.)).flex_none().text_color(colors(cx).muted)
}

/// 给每个词出现的位置加底色。
pub fn marked(text: impl Into<SharedString>, terms: &[String], cx: &App) -> AnyElement {
    let text = text.into();
    let ranges = term_ranges(&text, terms);
    if ranges.is_empty() {
        return div().truncate().child(text).into_any_element();
    }
    let style = HighlightStyle {
        background_color: Some(colors(cx).mark),
        color: Some(colors(cx).ink),
        font_weight: Some(bold()),
        ..HighlightStyle::default()
    };
    let styled = StyledText::new(text).with_highlights(ranges.into_iter().map(|r| (r, style)));
    div().truncate().child(styled).into_any_element()
}

/// 按核心库搜索的规则（全部字符不分大小写）找出要标记的范围，已合并重叠。
fn term_ranges(text: &str, terms: &[String]) -> Vec<Range<usize>> {
    // 转小写可能改变长度，逐字记下原来的位置。
    let mut lower = String::new();
    let mut origin = Vec::new();
    for (at, c) in text.char_indices() {
        for l in c.to_lowercase() {
            origin.extend(std::iter::repeat_n(at, l.len_utf8()));
            lower.push(l);
        }
    }
    origin.push(text.len());
    let end_of = |i: usize| {
        let last = origin[i - 1];
        last + text[last..].chars().next().map_or(0, char::len_utf8)
    };
    let mut found: Vec<Range<usize>> = terms
        .iter()
        .map(|t| t.to_lowercase())
        .filter(|t| !t.is_empty())
        .flat_map(|t| lower.match_indices(&t).map(|(i, m)| origin[i]..end_of(i + m.len())).collect::<Vec<_>>())
        .collect();
    found.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::new();
    for r in found {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_follow_the_original_text() {
        let terms = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(term_ranges("Report 日报 report", &terms(&["REPORT", "日报"])), [0..6, 7..13, 14..20]);
        assert_eq!(term_ranges("abcd", &terms(&["abc", "bcd"])), [Range { start: 0, end: 4 }]);
        // İ 的小写有两个字符。
        assert_eq!(term_ranges("İx", &terms(&["x"])), [Range { start: 2, end: 3 }]);
        assert!(term_ranges("abc", &terms(&[""])).is_empty());
    }
}

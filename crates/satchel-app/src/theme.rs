//! 外观：纸墨配色、字体，跟随系统明暗。

use gpui_kit::{
    App, Div, FontWeight, Global, Hsla, Styled, Window, WindowAppearance,
    component::{
        highlighter::HighlightTheme,
        theme::{Theme, ThemeMode},
    },
    div, px, rgb,
};
use std::sync::Arc;

/// 界面字体。中文粗体要由字体自己提供，所以必须指定带粗体的中文字体。
const UI_FONTS: [&str; 5] =
    ["Noto Sans CJK SC", "Noto Sans SC", "Source Han Sans SC", "Source Han Sans CN", "WenQuanYi Micro Hei"];
/// 等宽字体。自带中文字形的排在前面：中英文列宽对得齐，没有连字，
/// 换行排版也不用反复找回退字体，实测比 JetBrains Mono 快近两倍。
const MONO_FONTS: [&str; 5] =
    ["Noto Sans Mono CJK SC", "Sarasa Mono SC", "JetBrains Mono", "Noto Sans Mono", "DejaVu Sans Mono"];

pub const SMALL: gpui_kit::Pixels = px(13.);

#[derive(Debug, Clone, Copy)]
pub struct Colors {
    pub dark: bool,
    pub paper: Hsla,
    pub ink: Hsla,
    pub accent: Hsla,
    pub danger: Hsla,
    /// 次要文字。
    pub muted: Hsla,
    pub line: Hsla,
    pub strong_line: Hsla,
    /// 导航和底栏的底色。
    pub band: Hsla,
    pub field: Hsla,
    pub hover: Hsla,
    pub selected: Hsla,
    /// 命中文字的底色。
    pub mark: Hsla,
    /// 查找时当前这一处的底色。
    pub current_mark: Hsla,
}

impl Global for Colors {}

impl Colors {
    fn new(dark: bool) -> Colors {
        let (paper, ink, accent, danger) =
            if dark { (0x161615, 0xeae8e3, 0xe3a55a, 0xf08a7e) } else { (0xf6f5f1, 0x1d1d1b, 0x97590f, 0xb3261e) };
        let ink_at = |percent: f32| mix(ink, paper, percent / 100.).into();
        Colors {
            dark,
            paper: rgb(paper).into(),
            ink: rgb(ink).into(),
            accent: rgb(accent).into(),
            danger: rgb(danger).into(),
            muted: ink_at(68.),
            line: ink_at(13.),
            strong_line: ink_at(26.),
            band: ink_at(3.5),
            field: ink_at(5.5),
            hover: ink_at(4.),
            selected: ink_at(8.5),
            mark: mix(accent, paper, 0.24).into(),
            current_mark: mix(accent, paper, 0.6).into(),
        }
    }
}

/// 与 CSS 的 `color-mix(in srgb, …)` 一致。
fn mix(a: u32, b: u32, share: f32) -> gpui_kit::Rgba {
    let (a, b) = (rgb(a), rgb(b));
    let channel = |a: f32, b: f32| a * share + b * (1. - share);
    gpui_kit::Rgba { r: channel(a.r, b.r), g: channel(a.g, b.g), b: channel(a.b, b.b), a: 1. }
}

pub fn colors(cx: &App) -> Colors {
    *cx.global::<Colors>()
}

pub fn is_dark(appearance: WindowAppearance) -> bool {
    matches!(appearance, WindowAppearance::Dark | WindowAppearance::VibrantDark)
}

/// 窗口外观变了就换配色。
pub fn follow_system(window: &mut Window, cx: &mut App) {
    let dark = is_dark(window.appearance());
    if colors(cx).dark != dark {
        apply(dark, cx);
    }
}

pub fn apply(dark: bool, cx: &mut App) {
    let c = Colors::new(dark);
    cx.set_global(c);
    let available = cx.text_system().all_font_names();
    let pick = |wanted: &[&'static str]| wanted.iter().copied().find(|f| available.iter().any(|a| a == f));
    let (ui, mono) = (pick(&UI_FONTS), pick(&MONO_FONTS));
    // 先切到组件库同明暗的内置主题，再换成这里的配色。
    Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    Theme::update(cx, |theme| {
        let t = &mut theme.colors;
        t.background = c.paper;
        t.foreground = c.ink;
        t.muted = c.field;
        t.muted_foreground = c.muted;
        t.border = c.line;
        t.input = c.strong_line;
        t.ring = c.ink;
        t.caret = c.ink;
        t.selection = c.mark;
        (t.link, t.link_hover, t.link_active) = (c.accent, c.accent, c.accent);
        (t.primary, t.primary_hover, t.primary_active, t.primary_foreground) = (c.ink, c.ink, c.ink, c.paper);
        (t.secondary, t.secondary_hover, t.secondary_active) = (c.paper, c.hover, c.selected);
        t.secondary_foreground = c.ink;
        (t.button, t.button_hover, t.button_active) = (c.paper, c.hover, c.selected);
        t.button_foreground = c.ink;
        (t.button_secondary, t.button_secondary_hover, t.button_secondary_active) = (c.paper, c.hover, c.selected);
        t.button_secondary_foreground = c.ink;
        (t.accent, t.accent_foreground) = (c.hover, c.ink);
        (t.popover, t.popover_foreground) = (c.paper, c.ink);
        (t.list, t.list_even, t.list_head) = (c.paper, c.paper, c.band);
        (t.list_hover, t.list_active, t.list_active_border) = (c.hover, c.selected, c.strong_line);
        (t.table, t.table_even, t.table_head) = (c.paper, c.paper, c.band);
        (t.table_hover, t.table_active, t.table_active_border) = (c.hover, c.selected, c.strong_line);
        (t.table_head_foreground, t.table_row_border) = (c.ink, c.line);
        (t.scrollbar, t.scrollbar_thumb, t.scrollbar_thumb_hover) =
            (gpui_kit::transparent_black(), c.strong_line, c.muted);
        (t.danger, t.danger_foreground) = (c.danger, c.paper);
        theme.highlight_theme = highlight(dark, &theme.highlight_theme);
        if let Some(ui) = ui {
            theme.font_family = ui.into();
        }
        if let Some(mono) = mono {
            theme.mono_font_family = mono.into();
        }
        theme.font_size = px(15.);
        // 汉字占两格：14 像素时一格正好 7 像素。
        theme.mono_font_size = px(14.);
        theme.radius = px(0.);
        theme.radius_lg = px(0.);
        theme.window_radius = px(0.);
        theme.shadow = false;
        theme.focus_ring = true;
    });
    cx.refresh_windows();
}

/// 语法配色沿用组件库的内置主题，只把底色和行号换成这里的。
fn highlight(dark: bool, base: &Arc<HighlightTheme>) -> Arc<HighlightTheme> {
    let c = Colors::new(dark);
    let mut theme = (**base).clone();
    theme.style.editor_background = Some(c.paper);
    theme.style.editor_foreground = Some(c.ink);
    theme.style.editor_line_number = Some(c.muted);
    theme.style.editor_active_line_number = Some(c.muted);
    theme.style.editor_active_line = Some(c.paper);
    Arc::new(theme)
}

pub fn bold() -> FontWeight {
    FontWeight::SEMIBOLD
}

/// 13px 的次要文字。
pub fn note(cx: &App) -> Div {
    div().text_size(SMALL).line_height(px(20.)).text_color(colors(cx).muted)
}

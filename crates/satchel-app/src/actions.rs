//! 快捷键。

use gpui_kit::{App, KeyBinding};

gpui_kit::actions!(
    satchel,
    [
        FocusSearch,
        FocusList,
        Find,
        FindNext,
        FindPrevious,
        OpenExternal,
        Refresh,
        Close,
        Up,
        Down,
        Left,
        Right,
        PageUp,
        PageDown,
        First,
        Last,
        Open,
    ]
);

/// 要在组件库初始化之后调用：同一层里后绑定的优先。
pub fn bind(cx: &mut App) {
    let app = Some("Satchel");
    cx.bind_keys([
        KeyBinding::new("ctrl-k", FocusSearch, app),
        KeyBinding::new("ctrl-f", Find, app),
        KeyBinding::new("f3", FindNext, app),
        KeyBinding::new("shift-f3", FindPrevious, app),
        KeyBinding::new("ctrl-o", OpenExternal, app),
        KeyBinding::new("f5", Refresh, app),
        KeyBinding::new("escape", Close, app),
        // 搜索框里按向下键进入结果。
        KeyBinding::new("down", FocusList, Some("SearchBox > Input")),
    ]);
    for area in ["Nav", "FileList", "PreviewBody"] {
        let area = Some(area);
        cx.bind_keys([
            KeyBinding::new("up", Up, area),
            KeyBinding::new("down", Down, area),
            KeyBinding::new("left", Left, area),
            KeyBinding::new("right", Right, area),
            KeyBinding::new("pageup", PageUp, area),
            KeyBinding::new("pagedown", PageDown, area),
            KeyBinding::new("home", First, area),
            KeyBinding::new("end", Last, area),
            KeyBinding::new("enter", Open, area),
        ]);
    }
}

//! 快捷键。

use gpui_kit::{App, KeyBinding, NoAction};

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
        Save,
        Add,
        PasteFile,
        Delete,
        Rename,
        SelectAll,
        ShowShortcuts,
        ToggleNav,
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
        KeyBinding::new("ctrl-s", Save, app),
        KeyBinding::new("ctrl-n", Add, app),
        KeyBinding::new("ctrl-b", ToggleNav, app),
        KeyBinding::new("ctrl-/", ShowShortcuts, app),
        // 输入框和编辑器有自己的粘贴，它们在更里层，优先。
        KeyBinding::new("ctrl-v", PasteFile, app),
        KeyBinding::new("delete", Delete, Some("FileList")),
        KeyBinding::new("ctrl-a", SelectAll, Some("FileList")),
        KeyBinding::new("f2", Rename, Some("Nav")),
        KeyBinding::new("delete", Delete, Some("Nav")),
        KeyBinding::new("f2", Rename, Some("FileList")),
        KeyBinding::new("enter", NoAction, Some(crate::forms::BODY)),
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

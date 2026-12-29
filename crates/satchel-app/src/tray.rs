//! Linux / KDE Wayland 系统托盘（StatusNotifierItem / D-Bus）。

use ksni::blocking::{Handle, TrayMethods};
use std::{env, path::PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    QuickAdd,
    Quit,
}

pub struct SatchelTray {
    tx: async_channel::Sender<TrayCommand>,
}

impl ksni::Tray for SatchelTray {
    fn id(&self) -> String {
        "satchel".into()
    }

    fn title(&self) -> String {
        "Satchel".into()
    }

    fn icon_name(&self) -> String {
        "satchel".into()
    }

    fn icon_theme_path(&self) -> String {
        icon_theme_dir().map(|p| p.display().to_string()).unwrap_or_default()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            icon_name: "satchel".into(),
            icon_pixmap: Vec::new(),
            title: "Satchel".into(),
            description: "本机工作资料管理".into(),
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.try_send(TrayCommand::Show);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        vec![
            StandardItem {
                label: "打开 Satchel".into(),
                icon_name: "window-restore".into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.try_send(TrayCommand::Show);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "新增文件".into(),
                icon_name: "document-new".into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.try_send(TrayCommand::QuickAdd);
                }),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: "退出 Satchel".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.try_send(TrayCommand::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// 启动系统托盘。在无 D-Bus / 无托盘宿主的环境下返回 `None`，主程序照常运行。
pub fn start() -> Option<(Handle<SatchelTray>, async_channel::Receiver<TrayCommand>)> {
    let (tx, rx) = async_channel::unbounded();
    let tray = SatchelTray { tx };
    let handle = tray.spawn().ok()?;
    Some((handle, rx))
}

fn icon_theme_dir() -> Option<PathBuf> {
    let data = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(data.join("icons/hicolor"))
}

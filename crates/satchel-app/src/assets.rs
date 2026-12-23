//! 图标：只打包用到的几个，其余用组件库默认的。

use gpui_kit::{
    AssetSource, Result, SharedString,
    assets::{Assets as KitAssets, IconName},
};
use std::borrow::Cow;

use crate::kind::Kind;

gpui_kit::assets::icon_assets!(
    Icons,
    [
        Bell,
        Database,
        FileCode,
        FileSymlink,
        FileText,
        Folder,
        FolderGit2,
        Image,
        Menu,
        RefreshCw,
        Search,
        Settings,
        SquareTerminal,
        Table,
        Trash,
    ]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let found = match Icons.load(path)? {
            Some(bytes) => Some(bytes),
            None => KitAssets.load(path)?,
        };
        Ok(found.map(|bytes| if path.ends_with(".svg") { thin(bytes) } else { bytes }))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = Icons.list(path)?;
        all.extend(KitAssets.list(path)?);
        Ok(all)
    }
}

/// 图标描边从 2 改成 1.5，与细线风格一致。
fn thin(svg: Cow<'static, [u8]>) -> Cow<'static, [u8]> {
    match std::str::from_utf8(&svg) {
        Ok(text) if text.contains("stroke-width=\"2\"") => {
            Cow::Owned(text.replace("stroke-width=\"2\"", "stroke-width=\"1.5\"").into_bytes())
        }
        _ => svg,
    }
}

pub fn file_icon(name: &str) -> IconName {
    match Kind::of(name) {
        Kind::Markdown | Kind::Other => IconName::FileText,
        Kind::Sql => IconName::Database,
        Kind::Code | Kind::Json | Kind::Html => IconName::FileCode,
        Kind::Log => IconName::SquareTerminal,
        Kind::Csv => IconName::Table,
        Kind::Image => IconName::Image,
        Kind::External => IconName::FileSymlink,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 漏打包时图标会悄悄不显示。
    #[test]
    fn icons_are_bundled_with_thin_strokes() {
        let files = ["a.md", "a.sql", "a.rs", "a.log", "a.csv", "a.png", "a.pdf"].map(file_icon);
        let others = [
            IconName::Bell,
            IconName::Folder,
            IconName::FolderGit2,
            IconName::Menu,
            IconName::RefreshCw,
            IconName::Search,
            IconName::Settings,
            IconName::Trash,
        ];
        for icon in others.into_iter().chain(files) {
            let svg = AppAssets.load(&icon.path()).unwrap().expect("图标在包里");
            assert!(String::from_utf8_lossy(&svg).contains("stroke-width=\"1.5\""));
        }
    }
}

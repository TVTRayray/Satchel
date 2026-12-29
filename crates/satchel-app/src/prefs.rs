//! 界面本地偏好与窗口状态：栏宽、侧栏折叠、外观主题、字号与上次位置。
//! 存在 `$XDG_STATE_HOME/satchel/ui.json`，不影响 `config.toml` 和核心库。

use crate::listing::Place;
use satchel_core::ProjectName;
use serde::{Deserialize, Serialize};
use std::{env, fs, path::PathBuf};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [ThemeChoice; 3] = [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark];

    pub fn label(self) -> &'static str {
        match self {
            ThemeChoice::System => "跟随系统",
            ThemeChoice::Light => "浅色",
            ThemeChoice::Dark => "深色",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SavedPlace {
    All,
    Client { client: String },
    Project { client: String, project: String },
    Task { client: String, project: String, task: String },
}

impl SavedPlace {
    pub fn from_place(place: &Place) -> SavedPlace {
        match place {
            Place::All => SavedPlace::All,
            Place::Client(c) => SavedPlace::Client { client: c.clone() },
            Place::Project(p) => SavedPlace::Project { client: p.client.clone(), project: p.name.clone() },
            Place::Task(p, t) => {
                SavedPlace::Task { client: p.client.clone(), project: p.name.clone(), task: t.clone() }
            }
        }
    }

    pub fn into_place(self) -> Place {
        match self {
            SavedPlace::All => Place::All,
            SavedPlace::Client { client } => Place::Client(client),
            SavedPlace::Project { client, project } => {
                ProjectName::new(&client, &project).map_or(Place::All, Place::Project)
            }
            SavedPlace::Task { client, project, task } => {
                ProjectName::new(&client, &project).map_or(Place::All, |p| Place::Task(p, task))
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPrefs {
    pub window_width: Option<f32>,
    pub window_height: Option<f32>,
    pub nav_width: f32,
    pub list_width: Option<f32>,
    pub nav_collapsed: bool,
    pub theme: ThemeChoice,
    pub font_scale: f32,
    pub close_to_tray: bool,
    pub last_place: Option<SavedPlace>,
}

impl Default for UiPrefs {
    fn default() -> Self {
        UiPrefs {
            window_width: None,
            window_height: None,
            nav_width: 232.,
            list_width: None,
            nav_collapsed: false,
            theme: ThemeChoice::System,
            font_scale: 1.0,
            close_to_tray: true,
            last_place: None,
        }
    }
}

impl UiPrefs {
    pub fn load() -> UiPrefs {
        if cfg!(test) {
            return UiPrefs::default();
        }
        let Some(path) = location() else { return UiPrefs::default() };
        let Ok(text) = fs::read_to_string(&path) else { return UiPrefs::default() };
        let mut prefs: UiPrefs = serde_json::from_str(&text).unwrap_or_default();
        prefs.clamp();
        prefs
    }

    pub fn save(&self) {
        if cfg!(test) {
            return;
        }
        let Some(path) = location() else { return };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let Ok(text) = serde_json::to_string_pretty(self) else { return };
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, text).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }

    pub fn clamp(&mut self) {
        self.nav_width = self.nav_width.clamp(170., 420.);
        if let Some(w) = &mut self.list_width {
            *w = w.clamp(260., 680.);
        }
        self.font_scale = self.font_scale.clamp(0.85, 1.3);
    }
}

fn location() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
        return Some(dir.join("satchel/ui.json"));
    }
    let home = env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute())?;
    Some(home.join(".local/state/satchel/ui.json"))
}

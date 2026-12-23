//! Satchel 核心库：存放、索引、旧版本、回收站和权限。
//!
//! 所有操作都从 [`Satchel`] 进入，权限检查只在那里做。命令行以 [`Caller::agent`] 打开，
//! 界面以 [`Caller::human`] 打开。存放路径里的文件和 JSON 是唯一依据，索引随时可以删掉重建。

mod api;
mod cleanup;
mod config;
mod error;
mod fsx;
mod git;
mod hook;
mod index;
mod layout;
mod manage;
mod moving;
mod names;
mod project;
mod scan;
mod swap;
#[cfg(test)]
mod tests;
pub mod text;

pub use api::{
    Added, Caller, Changed, Destination, FileInfo, Filter, Hit, Input, NewFile, Opened, Overview, Projects,
    Registration, Reindexed, Satchel, Scope, SearchResult, Status, Target, TrashEntry, TrashList, UnreadableTrash,
    Versions,
};
pub use cleanup::{Cleanup, KEEP_DAYS, KEEP_VERSIONS, Purged};
pub use config::{Config, Permissions, expand};
pub use error::{Error, Result};
pub use git::repo_of;
pub use hook::{HookState, hook_state};
pub use index::TEXT_INDEX_LIMIT;
pub use layout::{VERSION_SIZE_LIMIT, VersionRecord, keeps_versions};
pub use manage::Managed;
pub use moving::{Moved, OldRoot};
pub use names::{DEFAULT_CLIENT, DEFAULT_TASK, ProjectName, SHARED_PROJECT, Usage, is_log, printable};
pub use project::{BrokenProject, Project, RepoRef};
pub use scan::{EXTERNAL, Warning, is_under};

//! 对外的统一入口。每个操作先检查权限，再加锁、扫描、执行。

use crate::{
    cleanup::{self, Cleanup, Purged},
    config::{self, Config, Permissions},
    error::{Error, IoContext, Result},
    fsx::{self, FORMAT, Staged, Stat},
    git,
    index::Index,
    layout::{Alert, BrokenTrash, Entry, Layout, TaskMeta, TrashItem, TrashRecord, VersionRecord, keeps_versions},
    manage,
    names::{
        DEFAULT_CLIENT, DEFAULT_TASK, ProjectName, SHARED_PROJECT, StorePath, Usage, check_name, printable, shown,
    },
    project::{BrokenProject, Project, Registry, RepoRef},
    scan::{self, EXTERNAL, Node, Snapshot, Warning},
    swap,
    text::{self, Text},
};
use jiff::Timestamp;
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

/// 界面操作记在这个名下。
const HUMAN: &str = "我";

/// 谁在操作。`label` 记为文件的来源。
#[derive(Debug, Clone)]
pub struct Caller {
    agent: bool,
    label: String,
}

impl Caller {
    /// 界面：不受开关限制。
    pub fn human() -> Caller {
        Caller { agent: false, label: HUMAN.into() }
    }

    /// 命令行：受五个开关限制。
    pub fn agent(label: &str) -> Result<Caller> {
        let label = label.trim();
        if label.is_empty() || label.chars().count() > 64 || label.chars().any(char::is_control) {
            return Err(Error::Invalid("来源名称要在 1 到 64 个字之间，不能有控制字符".into()));
        }
        // 只比较文字部分，夹带标点或不可见字符也不行。
        let bare: String = label.chars().filter(|c| c.is_alphanumeric()).collect();
        if [HUMAN, EXTERNAL].contains(&bare.as_str()) {
            return Err(Error::Invalid(format!(
                "来源名称不能用“{}”：“{HUMAN}”留给界面操作，“{EXTERNAL}”留给外部软件的改动",
                printable(label)
            )));
        }
        Ok(Caller { agent: true, label: label.into() })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Add,
    View,
    Edit,
    Delete,
}

/// 指明一个已有的文件。
#[derive(Debug, Clone, Default)]
pub struct Target {
    /// 文件名、`用途/文件名`、`任务/用途/文件名`、存放路径下的绝对路径，或文件编号。
    pub file: String,
    /// 不填就是当前项目。
    pub project: Option<ProjectName>,
    /// 读到的是哪个版本（[`FileInfo::revision`]）。内容已变时返回 [`Error::Conflict`]。
    pub expected: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub enum Scope {
    #[default]
    Current,
    Project(ProjectName),
    All,
}

#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub scope: Scope,
    pub client: Option<String>,
    pub task: Option<String>,
    pub usage: Option<Usage>,
    /// 要同时带有这些标签。
    pub tags: Vec<String>,
    /// 文件名包含这段文字，不分大小写。
    pub name: Option<String>,
    /// 按修改时间，含起点，不含终点。
    pub since: Option<Timestamp>,
    pub until: Option<Timestamp>,
}

impl Filter {
    /// 文件是否符合这些条件。界面用它在已有的清单里筛选，与 [`Satchel::list`] 是同一套规则。
    ///
    /// 没有“当前项目”可比，所以 [`Scope::Current`] 与 [`Scope::All`] 在这里都不限制项目。
    pub fn accepts(&self, file: &FileInfo) -> bool {
        let in_scope = match &self.scope {
            Scope::Project(p) => file.client == p.client && file.project == p.name,
            Scope::Current | Scope::All => true,
        };
        in_scope
            && self.client.as_ref().is_none_or(|c| &file.client == c)
            && self.task.as_ref().is_none_or(|t| &file.task == t)
            && self.usage.is_none_or(|u| file.usage == Some(u))
            && self.tags.iter().all(|t| file.tags.contains(t))
            && self.name.as_ref().is_none_or(|q| file.name.to_lowercase().contains(&q.to_lowercase()))
            && self.since.is_none_or(|t| file.changed_at >= t)
            && self.until.is_none_or(|t| file.changed_at < t)
    }
}

pub enum Input<'a> {
    Path(&'a Path),
    Reader(&'a mut dyn Read),
}

#[derive(Debug, Clone, Default)]
pub struct NewFile {
    pub project: Option<ProjectName>,
    pub task: Option<String>,
    pub usage: Option<Usage>,
    /// 从文件读取时默认用原文件名。
    pub name: Option<String>,
    pub tags: Vec<String>,
    /// 存好后删除原文件。原文件在 git 仓库里时拒绝。
    pub remove_source: bool,
}

/// 改名或移动的去向，不填的保持不变。
#[derive(Debug, Clone, Default)]
pub struct Destination {
    pub project: Option<ProjectName>,
    pub task: Option<String>,
    pub usage: Option<Usage>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Registration {
    /// 默认“个人”。
    pub client: Option<String>,
    /// 默认取第一个代码目录的名称。
    pub name: Option<String>,
    pub repos: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileInfo {
    pub id: String,
    pub client: String,
    pub project: String,
    pub task: String,
    /// 文件不在四个用途目录里时为空。
    pub usage: Option<Usage>,
    pub name: String,
    /// 绝对路径。
    pub path: PathBuf,
    pub tags: Vec<String>,
    pub source: String,
    pub added_at: Timestamp,
    pub changed_at: Timestamp,
    pub changed_by: String,
    pub size: u64,
    /// 内容的 BLAKE3 哈希，修改时用来确认没有被别人改过。
    pub revision: String,
    pub keeps_versions: bool,
}

impl FileInfo {
    /// 文件内容里用相对路径引用的另一个文件，返回解析掉 `..` 和符号链接之后的真实位置。
    ///
    /// `root` 是 [`Satchel::root`]。只认同一个项目目录里的普通文件：别的项目、存放路径之外，
    /// 以及 `.versions` 这类点开头的内部位置都不给。
    pub fn linked(&self, root: &Path, link: &str) -> Option<PathBuf> {
        if Path::new(link).is_absolute() {
            return None;
        }
        let project = root.join(&self.client).join(&self.project);
        let real = self.path.parent()?.join(link).canonicalize().ok()?;
        let inside = real.strip_prefix(&project).ok()?;
        let hidden = inside.iter().any(|part| part.as_encoded_bytes().starts_with(b"."));
        (!hidden && real.is_file()).then_some(real)
    }
}

#[derive(Debug, Serialize)]
pub struct Added {
    #[serde(flatten)]
    pub file: FileInfo,
    /// 要求移动，但原文件没能删掉。
    pub source_kept: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Changed {
    #[serde(flatten)]
    pub file: FileInfo,
    pub changed: bool,
    /// 改动前的内容记成了第几版。
    pub saved_version: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct Hit {
    #[serde(flatten)]
    pub file: FileInfo,
    /// 含有搜索词的前几行：行号和内容。只有文件名或标签匹配时为空。
    pub lines: Vec<(usize, String)>,
}

#[derive(Debug, Serialize)]
pub struct SearchResult {
    pub total: usize,
    pub hits: Vec<Hit>,
    /// 搜索范围内只索引了开头的大文件，它们后面的内容搜不到。
    pub partially_indexed: Vec<PathBuf>,
}

pub struct Opened {
    pub file: FileInfo,
    pub handle: File,
    /// 实际打开的这份内容的大小；看旧版本时与 `file.size` 不同。
    pub size: u64,
}

impl Opened {
    /// 读出全部字节，以及与这些字节严格对应的版本标识。
    pub fn bytes(&mut self) -> Result<(Vec<u8>, String)> {
        let mut bytes = Vec::new();
        self.handle.read_to_end(&mut bytes).at("读取", &self.file.path)?;
        let revision = blake3::hash(&bytes).to_hex().to_string();
        Ok((bytes, revision))
    }

    /// 按自动识别或指定的编码解码；不是文本时返回 `None`。
    pub fn text(&mut self, encoding: Option<&str>) -> Result<Option<(Text, String)>> {
        let (bytes, revision) = self.bytes()?;
        let text = match encoding {
            None => text::decode(&bytes, false),
            Some(label) => {
                Some(text::decode_as(&bytes, label).ok_or_else(|| Error::Invalid(format!("不认识编码 {label:?}")))?)
            }
        };
        Ok(text.map(|t| (t, revision)))
    }
}

#[derive(Debug, Serialize)]
pub struct Versions {
    #[serde(flatten)]
    pub file: FileInfo,
    pub versions: Vec<VersionRecord>,
}

#[derive(Debug, Serialize)]
pub struct TrashEntry {
    /// 恢复时用的回收站编号。
    pub trash_id: String,
    /// 删除之前的文件编号，恢复后不变。
    pub file: String,
    pub client: String,
    pub project: String,
    /// `任务/用途/文件名`
    pub original: String,
    pub name: String,
    pub size: u64,
    pub tags: Vec<String>,
    pub deleted_at: Timestamp,
    pub deleted_by: String,
}

#[derive(Debug, Serialize)]
pub struct TrashList {
    pub entries: Vec<TrashEntry>,
    pub unreadable: Vec<UnreadableTrash>,
}

/// 读不出来的回收站条目：记录损坏，或目录被换成了符号链接。没有改动它，但不能用命令恢复。
#[derive(Debug, Serialize)]
pub struct UnreadableTrash {
    pub trash_id: String,
    /// 内容所在的目录。
    pub directory: PathBuf,
}

#[derive(Debug)]
pub struct Projects {
    pub projects: Vec<Project>,
    /// 登记读不出来的，只列有权看到的。
    pub broken: Vec<BrokenProject>,
    /// 登记读不出来、又无权看到的有几个；关掉“查看”时不给。
    pub hidden_broken: usize,
}

#[derive(Debug)]
pub struct Status {
    pub root: PathBuf,
    pub config: PathBuf,
    pub permissions: Permissions,
    pub current: Option<Project>,
    /// 当前项目的任务；没有查看权限时为空。
    pub tasks: Vec<String>,
    /// 登记文件读不出来的项目，只列有权看到的。当前目录可能正属于其中一个。
    pub broken_projects: Vec<BrokenProject>,
    /// 登记读不出来、又无权看到的有几个；关掉“查看”时不给。
    pub hidden_broken_projects: usize,
    pub unreadable_trash: Vec<UnreadableTrash>,
    pub warnings: Vec<Warning>,
}

/// 一次扫描得到的全部内容，界面用它显示导航和列表。
#[derive(Debug)]
pub struct Overview {
    pub root: PathBuf,
    pub projects: Vec<Project>,
    pub broken_projects: Vec<BrokenProject>,
    /// 全部任务，含空的。
    pub tasks: Vec<(ProjectName, String)>,
    /// 最近修改的在前。
    pub files: Vec<FileInfo>,
    /// 最近删除的在前。
    pub trash: Vec<TrashEntry>,
    pub unreadable_trash: Vec<UnreadableTrash>,
    /// 整个不能动的目录和原因，位置相对存放路径。多半是某个任务的记录读不出来；里面的文件不在 `files` 里。
    pub sealed: BTreeMap<String, String>,
    /// 每次扫描都会重新发现的情况，问题解决后自己消失。
    pub warnings: Vec<Warning>,
    /// 只发生一次的事。这里只是看，仍留在磁盘上，用户看过后用 [`Satchel::dismiss_alerts`] 去掉。
    pub alerts: Vec<Warning>,
}

/// 只统计有权看到的范围。
#[derive(Debug)]
pub struct Reindexed {
    pub files: usize,
    pub unreadable_trash: Vec<UnreadableTrash>,
    pub warnings: Vec<Warning>,
}

pub struct Satchel {
    caller: Caller,
    pub(crate) config: Config,
    pub(crate) layout: Layout,
    pub(crate) index_file: PathBuf,
    current: Option<Project>,
    registry: Registry,
    /// 最近一次扫描发现的、还没说过的紧急情况，等 [`Satchel::take_alerts`] 取走。
    urgent: Mutex<Vec<Warning>>,
}

/// 持锁期间的一次操作。字段顺序即释放顺序：先关索引，最后放锁。
pub(crate) struct Session {
    pub index: Index,
    pub snap: Snapshot,
    _lock: File,
}

impl Satchel {
    /// 读配置并打开存放路径。`cwd` 用来判断当前项目，界面可以不给。
    pub fn open(caller: Caller, cwd: Option<&Path>) -> Result<Satchel> {
        Satchel::with_config(caller, Config::load()?, &config::index_dir()?, cwd)
    }

    /// 用现成的配置打开，索引放在 `index_dir`。
    pub fn with_config(caller: Caller, config: Config, index_dir: &Path, cwd: Option<&Path>) -> Result<Satchel> {
        let index_dir = config::resolve(index_dir);
        if config.root.canonicalize().is_ok_and(|root| index_dir.starts_with(root)) {
            return Err(Error::BadRoot(format!(
                "存放路径 {} 包含了索引目录 {}。请用户在配置里换一个目录",
                config.root.display(),
                index_dir.display()
            )));
        }
        let layout = Layout::open(&config.root)?;
        let index_file = Index::file(&index_dir, &layout.root);
        let registry = Registry::load(&layout)?;
        let current = match cwd {
            Some(dir) => registry.find(&dir.canonicalize().at("打开当前目录", dir)?)?.cloned(),
            None => None,
        };
        Ok(Satchel { caller, config, layout, index_file, current, registry, urgent: Mutex::default() })
    }

    /// 存放路径，已解析符号链接。
    pub fn root(&self) -> &Path {
        &self.layout.root
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    // ---- 权限 ----

    /// 只看开关，不看是哪个项目。在读写任何东西之前调用。
    fn check_switch(&self, action: Action) -> Result<()> {
        if !self.caller.agent {
            return Ok(());
        }
        let p = self.config.permissions;
        let (on, name, key) = match action {
            Action::Add => (p.add, "新增", "add"),
            Action::View => (p.view, "查看", "view"),
            Action::Edit => (p.edit, "修改", "edit"),
            Action::Delete => (p.delete, "删除", "delete"),
        };
        if on { Ok(()) } else { Err(self.switched_off(name, key)) }
    }

    fn check_cross(&self) -> Result<()> {
        if !self.caller.agent || self.config.permissions.cross_project {
            return Ok(());
        }
        Err(self.switched_off("跨项目访问", "cross_project"))
    }

    fn switched_off(&self, name: &str, key: &str) -> Error {
        Error::Denied(format!(
            "“{name}”权限已关闭，命令没有执行。只有用户本人能在 Satchel 界面的“设置”里打开它（{} 里 [permissions] 的 {key}）",
            self.config.path.display()
        ))
    }

    /// 关掉“查看”就是什么都不能看，所以看其他项目要同时打开“查看”和“跨项目访问”。
    fn authorize(&self, action: Action, project: &ProjectName) -> Result<()> {
        self.check_switch(action)?;
        if self.owns(project) {
            return Ok(());
        }
        if action == Action::View {
            return self.check_cross();
        }
        if self.is_shared(project) {
            if action == Action::Add {
                return Ok(());
            }
            return Err(Error::Denied(format!(
                "{} 里只能新增文件，不能修改、改名、移动、改标签、删除或恢复。命令没有执行",
                printable(&project.to_string())
            )));
        }
        Err(Error::Denied(format!(
            "不能写入其他项目：{} 不是当前目录所属的项目{}。命令没有执行",
            printable(&project.to_string()),
            self.current.as_ref().map(|c| format!("（当前是 {}）", printable(&c.name.to_string()))).unwrap_or_default()
        )))
    }

    fn can_view(&self, project: &ProjectName) -> bool {
        self.authorize(Action::View, project).is_ok()
    }

    /// 能不能按开关随意读写。agent 只有当前项目；“公共”除外，即使当前目录登记给了它，也只能往里新增。
    fn owns(&self, project: &ProjectName) -> bool {
        !self.caller.agent
            || (project.name != SHARED_PROJECT && self.current.as_ref().is_some_and(|c| &c.name == project))
    }

    /// 当前项目所属客户的“公共”。不看它建没建立。
    fn is_shared(&self, project: &ProjectName) -> bool {
        project.name == SHARED_PROJECT && self.current.as_ref().is_some_and(|c| c.name.client == project.client)
    }

    /// 当前项目所属客户的“公共”，存放跨项目资料。没有时在第一次存入时自动建立。
    pub fn shared_project(&self) -> Result<ProjectName> {
        Ok(ProjectName { client: self.current_project()?.client.clone(), name: SHARED_PROJECT.into() })
    }

    /// 提示信息里带有文件名，同样要按查看权限过滤。空路径表示与具体项目无关。
    fn can_view_path(&self, path: &str) -> bool {
        if path.is_empty() {
            return self.check_switch(Action::View).is_ok();
        }
        let mut parts = path.split('/');
        match (parts.next(), parts.next()) {
            (Some(client), Some(name)) => self.can_view(&ProjectName { client: client.into(), name: name.into() }),
            _ => self.check_switch(Action::View).and_then(|()| self.check_cross()).is_ok(),
        }
    }

    fn current_project(&self) -> Result<&ProjectName> {
        self.current.as_ref().map(|c| &c.name).ok_or_else(|| {
            let mut message = "当前目录不属于任何已登记的项目。先在代码目录里登记：\
                               satchel project register --client <客户> --name <项目>"
                .to_owned();
            let (visible, hidden) = self.sort_broken(self.registry.broken.clone());
            for broken in &visible {
                message.push_str(&format!("\n注意有登记文件读不出来，当前目录可能属于它：{}", broken.message));
            }
            if hidden > 0 {
                message.push_str(&format!(
                    "\n注意有 {hidden} 个登记读不出来，当前目录可能属于其中一个。请用户在界面里查看"
                ));
            }
            Error::NotRegistered(message)
        })
    }

    // ---- 会话 ----

    pub(crate) fn begin(&self) -> Result<Session> {
        let lock = self.layout.lock()?;
        self.begin_locked(lock)
    }

    fn begin_locked(&self, lock: File) -> Result<Session> {
        fsx::clean_tmp(&self.layout.tmp());
        let unfinished = manage::finish_rename(&self.layout).err();
        let mut standing = swap::recover(&self.layout)?;
        standing.extend(unfinished.map(|e| Warning {
            path: String::new(),
            message: format!("有一次项目改名没能收尾，回收站里可能还是旧的项目名，之后会再试：{e}"),
            urgent: true,
        }));
        standing.extend(self.layout.check_alert_files());
        let attempt = || {
            let index = Index::open(&self.index_file)?;
            let snap = scan::reconcile(&self.layout, &index)?;
            Ok::<_, Error>((index, snap))
        };
        let (index, mut snap) = match attempt() {
            Err(e) if e.is_broken_index() => {
                Index::delete(&self.index_file)?;
                attempt()?
            }
            other => other?,
        };
        snap.warnings.extend(standing);
        let told = self.layout.still_told(&snap.warnings);
        let news = |w: &&Warning| w.urgent && !told.contains(&(w.path.clone(), w.message.clone()));
        *self.urgent.lock().unwrap_or_else(|e| e.into_inner()) = snap.warnings.iter().filter(news).cloned().collect();
        Ok(Session { index, snap, _lock: lock })
    }

    /// 取走需要当场告诉调用者的事：外部删除、记录损坏、读不了的文件等。每次操作之后都应调用。
    ///
    /// 只返回有权看到的；其余留着，等有权看到的调用者来取。取过的不再返回：已经发生的事要等用户在界面上看过
    /// （[`Satchel::dismiss_alerts`]）才从磁盘上去掉，免得只有 agent 知道；仍没解决的情况在 [`Satchel::status`]
    /// 里一直列着，解决后又发生时会重新返回。
    pub fn take_alerts(&self) -> Result<Vec<Warning>> {
        let mut out = std::mem::take(&mut *self.urgent.lock().unwrap_or_else(|e| e.into_inner()));
        out.retain(|w| self.can_view_path(&w.path));
        if !out.is_empty() {
            let _lock = self.layout.lock()?;
            out = self.layout.tell(out);
        }
        if self.check_switch(Action::View).is_ok() && self.layout.has_alerts() {
            let _lock = self.layout.lock()?;
            let taken = self.layout.tell_alerts(|a| self.can_view_path(&a.path));
            out.extend(taken.into_iter().map(Warning::from));
        }
        Ok(out)
    }

    /// 去掉用户已经看过的提示；没看过的仍留在磁盘上。
    pub fn dismiss_alerts(&self, seen: &[Warning]) -> Result<()> {
        self.check_switch(Action::View)?;
        if !self.layout.has_alerts() {
            return Ok(());
        }
        let _lock = self.layout.lock()?;
        let wanted = |a: &Alert| self.can_view_path(&a.path) && seen.contains(&Warning::from(a.clone()));
        self.layout.drop_alerts(wanted)
    }

    /// 结果里列出全部看得到的情况，也就算说过了。
    fn visible_warnings(&self, session: Session) -> Vec<Warning> {
        let visible: Vec<Warning> =
            session.snap.warnings.iter().filter(|w| self.can_view_path(&w.path)).cloned().collect();
        self.layout.tell(visible.iter().filter(|w| w.urgent).cloned().collect());
        self.urgent.lock().unwrap_or_else(|e| e.into_inner()).clear();
        visible
    }

    /// 读不出来的登记：看得到的，和看不到的有几个。关掉“查看”时连个数也不给。
    fn sort_broken(&self, broken: Vec<BrokenProject>) -> (Vec<BrokenProject>, usize) {
        let (visible, hidden): (Vec<_>, Vec<_>) = broken.into_iter().partition(|b| self.can_view(&b.name));
        (visible, if self.check_switch(Action::View).is_ok() { hidden.len() } else { 0 })
    }

    /// 不知道属于哪个项目的条目也要提示，但只给编号和目录。
    fn visible_broken(&self, broken: Vec<BrokenTrash>, only: Option<&ProjectName>) -> Vec<UnreadableTrash> {
        broken
            .into_iter()
            .filter(|b| b.project.as_ref().is_none_or(|p| self.can_view(p) && only.is_none_or(|o| o == p)))
            .map(|b| UnreadableTrash { trash_id: b.id, directory: b.dir })
            .collect()
    }

    /// 存放路径里的相对位置；不在存放路径里时没有。不去看目标是否存在，以免由此透露出来。
    fn inside_store(&self, path: &Path) -> Option<String> {
        let path = std::path::absolute(path).ok()?;
        let base = path.ancestors().find(|p| p.canonicalize().is_ok_and(|real| real == self.layout.root))?;
        Some(path.strip_prefix(base).ok()?.to_str()?.to_owned())
    }

    /// 写明了其他项目的位置，按那个项目的权限答复，不管文件在不在。
    fn check_named_project(&self, action: Action, file: &str, absolute: bool) -> Result<()> {
        let mut parts = file.splitn(3, '/');
        if let (Some(client), Some(name), Some(_)) = (parts.next(), parts.next(), parts.next()) {
            let project = ProjectName { client: client.into(), name: name.into() };
            // 相对写法也可能是当前项目里的“任务/用途/…”，所以只认已登记的项目名（登记情况本来就公开）。
            if absolute || self.registry.get(&project).is_some() {
                return self.authorize(action, &project);
            }
        }
        Ok(())
    }

    /// 找到文件并检查对它所在项目的权限。
    ///
    /// 看不到的项目从一开始就排除在外，所以错误、退出码和重名提示都不会透露它们有没有某个文件。
    fn resolve(&self, session: &Session, action: Action, target: &Target) -> Result<Node> {
        let scope = target.project.as_ref().or(self.current.as_ref().map(|c| &c.name));
        let mut found: Vec<&Node> = Vec::new();
        let file = target.file.as_str();
        let visible = |n: &&Node| self.owns(&n.path.project) || self.can_view(&n.path.project);
        let exact = |key: &str| session.snap.nodes.get(key).filter(visible);
        if Path::new(file).is_absolute() {
            if let Some(key) = self.inside_store(Path::new(file)) {
                self.check_named_project(action, &key, true)?;
                found.extend(exact(&key));
            }
        } else {
            let nodes = || session.snap.nodes.values().filter(visible);
            let in_scope = || nodes().filter(|n| scope.is_none_or(|s| &n.path.project == s));
            found.extend(in_scope().filter(|n| n.path.in_project() == file));
            if found.is_empty() {
                let tail = format!("/{file}");
                found.extend(in_scope().filter(|n| n.path.in_project().ends_with(&tail)));
            }
            if found.is_empty() {
                self.check_named_project(action, file, false)?;
                found.extend(exact(file));
            }
            if found.is_empty() {
                found.extend(nodes().find(|n| n.entry.id == file));
            }
        }
        let node = match found.as_slice() {
            [node] => *node,
            [] => {
                // 没有当前项目时，先说清楚是没登记。
                if scope.is_none() && self.caller.agent {
                    self.current_project()?;
                }
                let mut message = format!("没有找到文件“{}”。可用 satchel list 查看", printable(file));
                let in_scope = |dir: &str| {
                    scope.is_none_or(|s| {
                        let project = s.to_string();
                        scan::is_under(dir, &project) || scan::is_under(&project, dir)
                    })
                };
                for (dir, _) in session.snap.sealed.iter().filter(|(d, _)| in_scope(d) && self.can_view_path(d)) {
                    message.push_str(&format!("\n注意 {} 暂时读不了，文件可能在里面", printable(dir)));
                }
                return Err(Error::NotFound(message));
            }
            many => {
                let mut message = format!("“{}”对应不止一个文件，请写成“任务/用途/文件名”或用编号", printable(file));
                for node in many.iter().filter(|n| self.can_view(&n.path.project)) {
                    message.push_str(&format!("\n  {}  {}", node.entry.id, printable(&node.path.in_project())));
                }
                return Err(Error::Ambiguous(message));
            }
        };
        self.authorize(action, &node.path.project)?;
        if let Some(expected) = &target.expected
            && *expected != node.entry.hash
        {
            return Err(Error::Conflict { expected: expected.clone(), actual: node.entry.hash.clone() });
        }
        Ok(node.clone())
    }

    /// 尽早拒绝：明确指定了项目时，或当前项目是“公共”、什么都改不了时，不必先扫描。
    fn check_target(&self, action: Action, target: &Target) -> Result<()> {
        self.check_switch(action)?;
        match (&target.project, &self.current) {
            (Some(project), _) => self.authorize(action, project),
            (None, Some(current)) if !self.owns(&current.name) => self.authorize(action, &current.name),
            _ => Ok(()),
        }
    }

    fn info(&self, node: &Node) -> FileInfo {
        let Node { path, entry, .. } = node;
        FileInfo {
            id: entry.id.clone(),
            client: path.project.client.clone(),
            project: path.project.name.clone(),
            task: path.task.clone(),
            usage: path.usage(),
            name: path.name().to_owned(),
            path: self.layout.root.join(path.to_string()),
            tags: entry.tags.clone(),
            source: entry.source.clone(),
            added_at: entry.added_at,
            changed_at: entry.changed_at,
            changed_by: entry.changed_by.clone(),
            size: entry.size,
            revision: entry.hash.clone(),
            keeps_versions: keeps_versions(path.name(), entry.size),
        }
    }

    // ---- 项目登记（不受开关控制）----

    pub fn projects(&self) -> Result<Projects> {
        let Registry { projects, broken } = Registry::load(&self.layout)?;
        let (broken, hidden_broken) = self.sort_broken(broken);
        Ok(Projects { projects, broken, hidden_broken })
    }

    /// 登记新项目。已经有的用 [`Satchel::edit_project`] 改，不在这里追加代码目录：没写名称时用的是目录名，
    /// 两个同名的仓库会不知不觉并成一个项目。
    pub fn register(&self, registration: &Registration) -> Result<Project> {
        let repos: Vec<RepoRef> =
            registration.repos.iter().map(|dir| RepoRef::from_dir(dir, &self.layout)).collect::<Result<_>>()?;
        let name = match (&registration.name, repos.first()) {
            (Some(name), _) => name.clone(),
            (None, Some(repo)) => repo.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            (None, None) => return Err(Error::Invalid("没有代码目录的项目必须写明项目名".into())),
        };
        let name = ProjectName::new(registration.client.as_deref().unwrap_or(DEFAULT_CLIENT), &name)?;
        let mut lock = self.layout.lock()?;
        let registry = Registry::load(&self.layout)?;
        self.check_readable(&registry, &name)?;
        if self.caller.agent {
            if name.name == SHARED_PROJECT && !repos.is_empty() {
                return Err(self.not_from_here(&name, "“公共”存放跨项目资料，不对应代码目录"));
            }
            // 加锁之后才看有没有登记过：两个进程同时登记同一个新项目，后到的也不能变成追加。
            if let Some(known) = registry.get(&name) {
                return self.registered_already(&registry, known, registration);
            }
            // 刚被外部删掉的项目，扫描之后资料才会出现在回收站里。
            lock = self.begin_locked(lock)?._lock;
            if self.has_material(&name)? {
                return Err(Error::Denied(format!(
                    "{} 没有登记，但存放目录或回收站里已有它的资料，没有登记。\
                     这种项目只能由用户本人在 Satchel 界面的“项目登记”里登记；新项目请换一个名称",
                    printable(&name.to_string())
                )));
            }
        }
        if registry.get(&name).is_some() {
            return Err(Error::Exists(format!(
                "“{} / {}”已经登记过。要改它请在列表里编辑；是另一个项目的，请换一个名称",
                printable(&name.client),
                printable(&name.name)
            )));
        }
        let _lock = lock;
        registry.register(&self.layout, &name, repos)
    }

    /// 项目目录里或回收站里有没有东西。登记之后就能读到它们，所以 agent 不能登记这样的项目，
    /// 否则等于绕过“跨项目访问”。空目录不算：登记做到一半被中断时会留下。
    pub(crate) fn has_material(&self, name: &ProjectName) -> Result<bool> {
        let dir = self.layout.root.join(&name.client).join(&name.name);
        let empty = match fs::read_dir(&dir) {
            Ok(mut entries) => entries.next().is_none(),
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        };
        let (items, broken) = self.layout.trash()?;
        Ok(!empty
            || items.iter().any(|t| &t.path.project == name)
            || broken.iter().any(|b| b.project.as_ref() == Some(name)))
    }

    /// 同样的内容再登记一次：什么也不改。多出代码目录就是追加，拒绝，否则随便一个目录都能变成别的项目。
    fn registered_already(&self, registry: &Registry, known: &Project, again: &Registration) -> Result<Project> {
        let mut project = known.clone();
        let mut named = Vec::new();
        for dir in &again.repos {
            let real = dir.canonicalize().at("打开代码目录", dir)?;
            if registry.find(&real)?.is_none_or(|p| p.name != known.name) {
                return Err(self.not_from_here(&known.name, "这个项目已经登记过，不能再加代码目录"));
            }
            named.push(RepoRef::from_dir(dir, &self.layout)?);
        }
        if !self.can_view(&known.name) {
            project.repos = named;
        }
        Ok(project)
    }

    fn not_from_here(&self, name: &ProjectName, why: &str) -> Error {
        Error::Denied(format!(
            "{why}，没有登记。命令行只能登记新项目；确实要给 {} 加代码目录，请用户在 Satchel 界面的“项目登记”里操作",
            printable(&name.to_string())
        ))
    }

    /// 已有登记但读不出来时不能覆盖。原因里带有路径，只给有权看到的。
    pub(crate) fn check_readable(&self, registry: &Registry, name: &ProjectName) -> Result<()> {
        match registry.broken.iter().find(|b| &b.name == name) {
            Some(broken) if self.can_view(name) => Err(Error::Corrupt(broken.message.clone())),
            Some(_) => Err(Error::Corrupt(format!(
                "{} 有登记但读不出来，没有改动。请用户在界面里查看原因",
                printable(&name.to_string())
            ))),
            None => Ok(()),
        }
    }

    pub fn status(&self) -> Result<Status> {
        let (broken_projects, hidden_broken_projects) = self.sort_broken(self.registry.broken.clone());
        let mut status = Status {
            root: self.layout.root.clone(),
            config: self.config.path.clone(),
            permissions: self.config.permissions,
            current: self.current.clone(),
            tasks: Vec::new(),
            broken_projects,
            hidden_broken_projects,
            unreadable_trash: Vec::new(),
            warnings: Vec::new(),
        };
        if self.check_switch(Action::View).is_err() {
            return Ok(status);
        }
        let session = self.begin()?;
        if let Some(current) = self.current.as_ref().filter(|c| self.can_view(&c.name)) {
            let prefix = format!("{}/", current.name);
            status.tasks =
                session.snap.tasks.iter().filter_map(|t| t.strip_prefix(&prefix)).map(str::to_owned).collect();
        }
        status.unreadable_trash = self.visible_broken(self.layout.trash()?.1, None);
        status.warnings = self.visible_warnings(session);
        Ok(status)
    }

    // ---- 查看 ----

    fn check_scope(&self, scope: &Scope) -> Result<Option<ProjectName>> {
        self.check_switch(Action::View)?;
        match scope {
            Scope::Current => {
                let name = self.current_project()?;
                self.authorize(Action::View, name)?;
                Ok(Some(name.clone()))
            }
            Scope::Project(name) => {
                self.authorize(Action::View, name)?;
                Ok(Some(name.clone()))
            }
            Scope::All => self.check_cross().map(|()| None),
        }
    }

    /// 最近修改的在前。
    fn select<'a>(
        &self,
        session: &'a Session,
        only: Option<&ProjectName>,
        filter: &Filter,
    ) -> Vec<(&'a Node, FileInfo)> {
        let nodes = session.snap.nodes.values().filter(|n| only.is_none_or(|p| &n.path.project == p));
        let mut found: Vec<_> = nodes.map(|n| (n, self.info(n))).filter(|(_, file)| filter.accepts(file)).collect();
        found.sort_by_key(|(_, file)| std::cmp::Reverse(file.changed_at));
        found
    }

    /// 最近修改的在前。
    pub fn list(&self, filter: &Filter) -> Result<Vec<FileInfo>> {
        let only = self.check_scope(&filter.scope)?;
        let session = self.begin()?;
        Ok(self.select(&session, only.as_ref(), filter).into_iter().map(|(_, file)| file).collect())
    }

    /// 全部项目、任务、文件和提示，只扫描一次。要能看所有项目才能用。
    pub fn overview(&self) -> Result<Overview> {
        self.check_scope(&Scope::All)?;
        let session = self.begin()?;
        let Registry { projects, broken } = Registry::load(&self.layout)?;
        let tasks = session.snap.tasks.iter().filter_map(|key| {
            let mut parts = key.splitn(3, '/');
            let project = ProjectName { client: parts.next()?.into(), name: parts.next()?.into() };
            Some((project, parts.next()?.to_owned()))
        });
        let (trash, broken_trash) = self.layout.trash()?;
        Ok(Overview {
            root: self.layout.root.clone(),
            projects,
            broken_projects: broken,
            tasks: tasks.collect(),
            files: self.select(&session, None, &Filter::default()).into_iter().map(|(_, file)| file).collect(),
            trash: trash.iter().filter(|t| t.present).map(|t| trash_entry(&t.id, &t.record, &t.path)).collect(),
            unreadable_trash: self.visible_broken(broken_trash, None),
            sealed: session.snap.sealed,
            warnings: session.snap.warnings,
            alerts: self.layout.peek_alerts().into_iter().map(Warning::from).collect(),
        })
    }

    /// 每个词都要出现在文件名、标签或内容里（不必在同一处）。词内的空格按原样匹配。
    pub fn search(&self, terms: &[String], filter: &Filter, limit: usize) -> Result<SearchResult> {
        let only = self.check_scope(&filter.scope)?;
        let terms: Vec<&str> = terms.iter().map(|t| t.trim()).collect();
        if terms.is_empty() || terms.iter().any(|t| t.is_empty()) {
            return Err(Error::Invalid("搜索词不能为空".into()));
        }
        let session = self.begin()?;
        let rows = session.index.rows()?;
        let row_of = |n: &Node| rows.get(&n.path.to_string());
        let mut nodes = self.select(&session, only.as_ref(), filter);
        let partially_indexed = nodes
            .iter()
            .filter(|(n, _)| row_of(n).is_some_and(|r| r.partial))
            .map(|(_, file)| file.path.clone())
            .collect();
        for term in &terms {
            let lower = term.to_lowercase();
            let in_text: HashSet<i64> = session.index.matching(term)?.into_iter().collect();
            nodes.retain(|(n, _)| {
                n.path.name().to_lowercase().contains(&lower)
                    || n.entry.tags.iter().any(|t| t.to_lowercase().contains(&lower))
                    || row_of(n).is_some_and(|r| in_text.contains(&r.rowid))
            });
        }
        let total = nodes.len();
        let mut hits = Vec::new();
        for (node, file) in nodes.into_iter().take(limit) {
            let body = row_of(node).map(|r| session.index.text(r.rowid)).transpose()?.flatten();
            let lines = body.map(|b| matching_lines(&b, &terms)).unwrap_or_default();
            hits.push(Hit { file, lines });
        }
        Ok(SearchResult { total, hits, partially_indexed })
    }

    /// 文件信息，含绝对路径。
    pub fn locate(&self, target: &Target) -> Result<FileInfo> {
        self.check_target(Action::View, target)?;
        let session = self.begin()?;
        Ok(self.info(&self.resolve(&session, Action::View, target)?))
    }

    /// 打开当前内容或某个旧版本。返回后已不占锁，慢慢读也不会挡住别人。
    pub fn read(&self, target: &Target, version: Option<u32>) -> Result<Opened> {
        self.check_target(Action::View, target)?;
        let session = self.begin()?;
        let node = self.resolve(&session, Action::View, target)?;
        let file = self.info(&node);
        let handle = match version {
            None => {
                let abs = self.layout.locate(&node.path, false)?;
                fsx::open_plain(&abs).at("读取", &abs)?
            }
            Some(n) => {
                // 打开后暂存文件即被删除，句柄仍可读。
                let staged = self.layout.stage_object(&self.version(&node, n)?.hash)?;
                File::open(&staged.path).at("读取旧版本", &staged.path)?
            }
        };
        let size = handle.metadata().at("读取", &file.path)?.len();
        Ok(Opened { file, handle, size })
    }

    /// 直接打开清单里的一个文件，不加锁也不扫描，用于在界面里快速切换。
    ///
    /// 内容可能比 `file` 新；文件已被移走时报错，重新取一次清单即可。
    pub fn open_listed(&self, file: &FileInfo) -> Result<Opened> {
        let project = ProjectName { client: file.client.clone(), name: file.project.clone() };
        self.authorize(Action::View, &project)?;
        let task = self.layout.root.join(&file.client).join(&file.project).join(&file.task);
        let rest = file.path.strip_prefix(&task).ok().and_then(Path::to_str);
        let rest = rest.filter(|r| !r.is_empty() && r.split('/').all(|part| !part.starts_with('.')));
        let rest = rest.ok_or_else(|| Error::NotFound(format!("{} 不在存放路径里", shown(&file.path))))?;
        let abs = self.layout.locate(&StorePath { project, task: file.task.clone(), rest: rest.into() }, false)?;
        let handle = fsx::open_plain(&abs).at("读取", &abs)?;
        let size = handle.metadata().at("读取", &abs)?.len();
        Ok(Opened { file: file.clone(), handle, size })
    }

    pub fn versions(&self, target: &Target) -> Result<Versions> {
        self.check_target(Action::View, target)?;
        let session = self.begin()?;
        let node = self.resolve(&session, Action::View, target)?;
        Ok(Versions { file: self.info(&node), versions: self.layout.history(&node.entry.id)? })
    }

    fn version(&self, node: &Node, n: u32) -> Result<VersionRecord> {
        self.layout.history(&node.entry.id)?.into_iter().find(|v| v.n == n).ok_or_else(|| {
            Error::NotFound(format!("“{}”没有第 {n} 版。可用 satchel versions 查看", printable(node.path.name())))
        })
    }

    // ---- 新增 ----

    /// 存入一个文件。同名文件已存在时拒绝，绝不覆盖。
    pub fn add(&self, input: Input<'_>, new: &NewFile) -> Result<Added> {
        self.check_switch(Action::Add)?;
        let project = match &new.project {
            Some(p) => p.clone(),
            None => self.current_project()?.clone(),
        };
        self.authorize(Action::Add, &project)?;
        let name = match (&new.name, &input) {
            (Some(name), _) => name.clone(),
            (None, Input::Path(path)) => path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| Error::Invalid(format!("{} 没有可用的文件名，请另外指定名称", path.display())))?
                .to_owned(),
            (None, Input::Reader(_)) => return Err(Error::Invalid("从标准输入存入时必须指定文件名".into())),
        };
        let usage = new.usage.unwrap_or_else(|| Usage::guess(&name));
        let path = StorePath::new(&project, new.task.as_deref().unwrap_or(DEFAULT_TASK), usage, &name)?;
        let tags = clean_tags(&new.tags)?;
        let advice = "不能再存一次；改位置请用 satchel mv";
        let (staged, source) = self.stage_input(input, new.remove_source, advice)?;

        let mut session = self.begin()?;
        self.check_sealed(&session, &path)?;
        let registry = Registry::load(&self.layout)?;
        if registry.get(&project).is_none() {
            let known_client = registry.projects.iter().any(|p| p.name.client == project.client);
            if project.name != SHARED_PROJECT || !known_client {
                return Err(Error::NotFound(format!("没有登记项目 {project}")));
            }
            self.check_readable(&registry, &project)?;
            registry.register(&self.layout, &project, Vec::new())?;
        }
        let now = Timestamp::now();
        let entry = Entry {
            id: fsx::new_id(),
            tags,
            source: self.caller.label.clone(),
            added_at: now,
            changed_at: now,
            changed_by: self.caller.label.clone(),
            hash: staged.hash.clone(),
            size: staged.size,
        };
        let abs = self.layout.locate(&path, true)?;
        // 先看一眼，免得被拒绝时白留一份基线；真正保证不覆盖的是改名那一步。
        if fs::symlink_metadata(&abs).is_ok() {
            return Err(self.taken(&path));
        }
        self.check_writable(&path)?;
        if keeps_versions(&name, staged.size) {
            self.layout.keep_object(&staged)?;
        }
        self.place_new(&staged.path, &abs, &path)?;
        staged.placed();
        let node = self.commit(&mut session, None, path, entry)?;
        let source_kept = source.and_then(|(path, stat)| remove_source(&path, stat).err());
        Ok(Added { file: self.info(&node), source_kept })
    }

    /// 在加锁之前读入内容，等待标准输入或复制大文件时不会挡住别人。
    ///
    /// `advice` 说明来源已经在存放路径里时该怎么办。
    fn stage_input(&self, input: Input<'_>, remove: bool, advice: &str) -> Result<(Staged, Option<(PathBuf, Stat)>)> {
        let path = match input {
            Input::Reader(reader) => return Ok((fsx::stage(&self.layout.tmp(), reader)?, None)),
            Input::Path(path) => path,
        };
        let refused = || Error::Invalid(format!("{} 在存放路径里，{advice}", path.display()));
        // 先按写法判断，免得由“打不开”与“在存放路径里”的区别看出文件在不在。
        if self.inside_store(path).is_some() {
            return Err(refused());
        }
        let real = path.canonicalize().at("打开", path)?;
        if real.starts_with(&self.layout.root) {
            return Err(refused());
        }
        if remove {
            // 删掉仓库里的文件会改变项目的 git 状态。
            if let Some(repo) = git::enclosing(&real) {
                return Err(Error::Invalid(format!(
                    "{} 在 git 仓库 {} 里，不能移动，以免改动项目。去掉移动选项即可复制存入",
                    path.display(),
                    repo.display()
                )));
            }
            if path.is_symlink() {
                return Err(Error::Invalid(format!("{} 是符号链接，只能复制存入", path.display())));
            }
        }
        let mut file = fsx::open_plain(&real).at("读取", path)?;
        let stat = Stat::from(&file.metadata().at("读取", path)?);
        let staged = fsx::stage(&self.layout.tmp(), &mut file)?;
        Ok((staged, remove.then_some((real, stat))))
    }

    /// 去向所在的任务读不了时，什么都不能往里放。
    fn check_sealed(&self, session: &Session, path: &StorePath) -> Result<()> {
        let Some((_, reason)) = session.snap.sealed(&path.task_key()) else { return Ok(()) };
        let why = if self.can_view(&path.project) { reason } else { "请用户在界面里查看原因" };
        Err(Error::Corrupt(format!("任务“{}”暂时不能存入，没有改动任何文件。{why}", printable(&path.task))))
    }

    /// 先动文件、后写记录，所以动之前要确认记录写得进去：不能报了失败，文件却已经变了。
    fn check_writable(&self, path: &StorePath) -> Result<()> {
        if self.layout.writable(&path.task_key()) {
            return Ok(());
        }
        let why =
            if self.can_view(&path.project) { "任务目录不可写" } else { "请用户在界面里查看原因" };
        Err(Error::Corrupt(format!("任务“{}”的记录写不进去，没有改动任何文件。{why}", printable(&path.task))))
    }

    fn place_new(&self, from: &Path, to: &Path, path: &StorePath) -> Result<()> {
        fsx::rename_noreplace(from, to).map_err(|source| match source.kind() {
            io::ErrorKind::AlreadyExists => self.taken(path),
            _ => Error::Io { context: format!("写入 {} 失败", printable(&to.display().to_string())), source },
        })
    }

    fn taken(&self, path: &StorePath) -> Error {
        let shown = printable(&path.in_project());
        // 存进“公共”时看不到、也改不了那里的文件，只说名字不能用。
        Error::Exists(if self.owns(&path.project) {
            format!("{shown} 已存在，没有覆盖。请换个文件名，或用 satchel write 修改它")
        } else {
            format!("“{shown}”这个名字已被占用，没有存入。请换个文件名")
        })
    }

    /// 文件已经就位后更新记录：先 `.meta.json`，再索引。跨任务移动时先写新位置再写旧位置。
    fn commit(&self, session: &mut Session, from: Option<&StorePath>, path: StorePath, entry: Entry) -> Result<Node> {
        let abs = self.layout.root.join(path.to_string());
        let stat = Stat::from(&fs::symlink_metadata(&abs).at("读取", &abs)?);
        // 不标 settled：就位之后外部软件可能已经又改过，下次扫描会核对哈希。
        let node = Node { path, entry, stat, settled: false };
        let (key, task) = (node.path.to_string(), node.path.task_key());
        let snap = &mut session.snap;
        let old = from.map(|p| (p.to_string(), p.task_key())).filter(|(k, _)| *k != key);
        if let Some((old_key, _)) = &old {
            snap.nodes.remove(old_key);
        }
        snap.nodes.insert(key.clone(), node.clone());
        snap.write_meta(&self.layout, &task)?;
        session.index.begin()?;
        if let Some((old_key, old_task)) = &old {
            if *old_task != task {
                snap.write_meta(&self.layout, old_task)?;
            }
            session.index.remove(old_key)?;
        }
        session.index.put(&node, &abs)?;
        session.index.commit()?;
        Ok(node)
    }

    // ---- 修改 ----

    /// 替换内容，原内容留作旧版本。内容相同时什么也不做。
    pub fn write(&self, target: &Target, input: Input<'_>) -> Result<Changed> {
        self.check_target(Action::Edit, target)?;
        let advice = "不能当作新内容的来源；要恢复旧版本请用 satchel revert";
        let (staged, _) = self.stage_input(input, false, advice)?;
        let mut session = self.begin()?;
        let node = self.resolve(&session, Action::Edit, target)?;
        self.replace(&mut session, node, staged)
    }

    /// 恢复旧版本；当前内容也会先留作旧版本。
    pub fn revert(&self, target: &Target, version: u32) -> Result<Changed> {
        self.check_target(Action::Edit, target)?;
        let mut session = self.begin()?;
        let node = self.resolve(&session, Action::Edit, target)?;
        let staged = self.layout.stage_object(&self.version(&node, version)?.hash)?;
        self.replace(&mut session, node, staged)
    }

    fn replace(&self, session: &mut Session, node: Node, staged: Staged) -> Result<Changed> {
        if staged.hash == node.entry.hash {
            return Ok(Changed { file: self.info(&node), changed: false, saved_version: None });
        }
        self.check_writable(&node.path)?;
        if keeps_versions(node.path.name(), staged.size) {
            self.layout.keep_object(&staged)?;
        }
        let abs = self.layout.locate(&node.path, false)?;
        self.ensure_baseline(&node, node.path.name(), &abs)?;
        let meta = fs::symlink_metadata(&abs).at("读取", &abs)?;
        // 扫描之后外部软件又保存过，这份内容还没有留底，不能盖掉。
        if Stat::from(&meta) != node.stat {
            return Err(just_changed(&node));
        }
        fs::set_permissions(&staged.path, meta.permissions()).at("设置权限", &staged.path)?;
        let (hash, size) = (staged.hash.clone(), staged.size);
        // 从上面核对到真正替换之间仍可能有人保存，由 swap 在替换之后再核对一次。
        if swap::replace(&self.layout, &node.path, &node.entry, &abs, staged)? == swap::Outcome::ChangedOutside {
            return Err(just_changed(&node));
        }
        let now = Timestamp::now();
        let saved_version = self.layout.add_version(&node.path, &node.entry, now)?;
        let entry = Entry { hash, size, changed_at: now, changed_by: self.caller.label.clone(), ..node.entry };
        let node = self.commit(session, None, node.path, entry)?;
        Ok(Changed { file: self.info(&node), changed: true, saved_version })
    }

    /// 把一份内容记成旧版本，不改动文件本身。界面里没保存的修改要让位给别人的改动时，用它留底。
    ///
    /// 与当前内容相同时不用留，返回 `None`。
    pub fn stash(&self, target: &Target, input: Input<'_>) -> Result<Option<u32>> {
        self.check_target(Action::Edit, target)?;
        let (staged, _) = self.stage_input(input, false, "不能当作旧版本的来源")?;
        let session = self.begin()?;
        let node = self.resolve(&session, Action::Edit, target)?;
        if staged.hash == node.entry.hash {
            return Ok(None);
        }
        let now = Timestamp::now();
        let (hash, size, changed_by) = (staged.hash.clone(), staged.size, self.caller.label.clone());
        if !keeps_versions(node.path.name(), size) {
            return Err(Error::Invalid(format!("“{}”这类文件不留旧版本", printable(node.path.name()))));
        }
        self.layout.keep_object(&staged)?;
        self.layout.add_version(&node.path, &Entry { hash, size, changed_at: now, changed_by, ..node.entry }, now)
    }

    /// 扫描时已留过基线；这里防的是 `.versions` 被人删过，以及文件刚变成要留版本的类型。
    fn ensure_baseline(&self, node: &Node, name: &str, file: &Path) -> Result<()> {
        if keeps_versions(name, node.entry.size) && !self.layout.has_object(&node.entry.hash, node.entry.size) {
            let staged = fsx::stage(&self.layout.tmp(), &mut fsx::open_plain(file).at("读取", file)?)?;
            self.layout.keep_object(&staged)?;
        }
        Ok(())
    }

    /// 改名或移动。目标位置已有文件时拒绝。
    pub fn relocate(&self, target: &Target, to: &Destination) -> Result<Changed> {
        self.check_target(Action::Edit, target)?;
        if let Some(project) = &to.project {
            self.authorize(Action::Edit, project)?;
        }
        if let Some(name) = &to.name {
            check_name("文件", name)?;
        }
        if let Some(task) = &to.task {
            check_name("任务", task)?;
        }
        let mut session = self.begin()?;
        let node = self.resolve(&session, Action::Edit, target)?;
        let project = to.project.clone().unwrap_or_else(|| node.path.project.clone());
        if Registry::load(&self.layout)?.get(&project).is_none() && project != node.path.project {
            return Err(Error::NotFound(format!("没有登记项目 {project}")));
        }
        // 用途目录以下可能还有用户自己建的子目录，移动时保留。
        let mut parts: Vec<&str> = node.path.rest.split('/').collect();
        if let Some(name) = &to.name {
            *parts.last_mut().expect("至少有文件名") = name;
        }
        if let Some(usage) = to.usage {
            if node.path.usage().is_some() {
                parts.remove(0);
            }
            parts.insert(0, usage.as_str());
        }
        let path = StorePath {
            project,
            task: to.task.clone().unwrap_or_else(|| node.path.task.clone()),
            rest: parts.join("/"),
        };
        if path == node.path {
            return Ok(Changed { file: self.info(&node), changed: false, saved_version: None });
        }
        self.check_sealed(&session, &path)?;
        let from = self.layout.locate(&node.path, false)?;
        let abs = self.layout.locate(&path, true)?;
        self.check_writable(&node.path)?;
        self.check_writable(&path)?;
        // 从日志改成普通文件后开始留版本，要先补一份基线。
        self.ensure_baseline(&node, path.name(), &from)?;
        self.place_new(&from, &abs, &path)?;
        let left = node.path.task_key();
        let node = self.commit(&mut session, Some(&node.path), path, node.entry)?;
        scan::drop_empty_task(&self.layout, &mut session.snap, &left, Duration::ZERO);
        Ok(Changed { file: self.info(&node), changed: true, saved_version: None })
    }

    pub fn tag(&self, target: &Target, add: &[String], remove: &[String]) -> Result<Changed> {
        self.check_target(Action::Edit, target)?;
        let add = clean_tags(add)?;
        let mut session = self.begin()?;
        let node = self.resolve(&session, Action::Edit, target)?;
        let mut tags = node.entry.tags.clone();
        tags.retain(|t| !remove.iter().any(|r| r.trim() == t));
        for tag in add {
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }
        if tags == node.entry.tags {
            return Ok(Changed { file: self.info(&node), changed: false, saved_version: None });
        }
        let node = self.commit(&mut session, None, node.path, Entry { tags, ..node.entry })?;
        Ok(Changed { file: self.info(&node), changed: true, saved_version: None })
    }

    // ---- 删除与回收站 ----

    /// 移入回收站，返回回收站条目。
    pub fn delete(&self, target: &Target) -> Result<TrashEntry> {
        self.check_target(Action::Delete, target)?;
        let mut session = self.begin()?;
        let node = self.resolve(&session, Action::Delete, target)?;
        let abs = self.layout.locate(&node.path, false)?;
        self.check_writable(&node.path)?;
        let record = TrashRecord {
            format: FORMAT,
            path: node.path.to_string(),
            entry: node.entry,
            deleted_at: Timestamp::now(),
            deleted_by: self.caller.label.clone(),
            external: false,
            restoring_to: None,
        };
        let id = fsx::new_id();
        self.layout.trash_file(&abs, &id, &record, node.path.name())?;
        session.snap.nodes.remove(&record.path);
        session.snap.write_meta(&self.layout, &node.path.task_key())?;
        session.index.begin()?;
        session.index.remove(&record.path)?;
        session.index.commit()?;
        scan::drop_empty_task(&self.layout, &mut session.snap, &node.path.task_key(), Duration::ZERO);
        Ok(trash_entry(&id, &record, &node.path))
    }

    /// 最近删除的在前。
    pub fn trash(&self, scope: &Scope) -> Result<TrashList> {
        let only = self.check_scope(scope)?;
        let _session = self.begin()?;
        let (items, broken) = self.layout.trash()?;
        let entries = items
            .iter()
            .filter(|t| t.present && only.as_ref().is_none_or(|p| &t.path.project == p))
            .map(|t| trash_entry(&t.id, &t.record, &t.path))
            .collect();
        Ok(TrashList { entries, unreadable: self.visible_broken(broken, only.as_ref()) })
    }

    /// 打开回收站里的一个文件用于预览。返回后已不占锁。
    pub fn read_trash(&self, trash_id: &str) -> Result<(TrashEntry, File, u64)> {
        self.only_human("预览回收站文件")?;
        let _session = self.begin()?;
        let (items, _) = self.layout.trash()?;
        let item = items
            .iter()
            .find(|t| t.id == trash_id && t.present)
            .ok_or_else(|| Error::NotFound(format!("回收站里没有编号 {trash_id:?}")))?;
        let handle = fsx::open_plain(&item.content).at("读取回收站文件", &item.content)?;
        let size = handle.metadata().at("读取回收站文件", &item.content)?.len();
        Ok((trash_entry(&item.id, &item.record, &item.path), handle, size))
    }

    /// 恢复到原位置；`name` 可改用另一个文件名。位置已被占用时拒绝，回收站里的内容不动。
    pub fn restore(&self, trash_id: &str, name: Option<&str>) -> Result<FileInfo> {
        self.check_switch(Action::Delete)?;
        if self.caller.agent {
            self.authorize(Action::Delete, self.current_project()?)?;
        }
        if let Some(name) = name {
            check_name("文件", name)?;
        }
        let mut session = self.begin()?;
        let (items, broken) = self.layout.trash()?;
        let visible = |p: &ProjectName| self.owns(p) || self.can_view(p);
        let found = items.iter().find(|t| t.id == trash_id && t.present && visible(&t.path.project));
        let item: &TrashItem = found.ok_or_else(|| {
            match broken.iter().find(|b| b.id == trash_id && b.project.as_ref().is_none_or(visible)) {
                Some(b) => Error::Corrupt(format!(
                    "回收站条目 {trash_id} 读不出来（记录损坏，或目录被换成了符号链接），没有恢复，也没有改动它。\
                     请用户到 {} 里看",
                    b.dir.display()
                )),
                None => Error::NotFound(format!("回收站里没有编号 {trash_id:?}。可用 satchel trash 查看")),
            }
        })?;
        self.authorize(Action::Delete, &item.path.project)?;
        let mut path = item.path.clone();
        if let Some(name) = name {
            path.rest = match path.rest.rsplit_once('/') {
                Some((dir, _)) => format!("{dir}/{name}"),
                None => name.to_owned(),
            };
        }
        self.check_sealed(&session, &path)?;
        let mut entry = item.record.entry.clone();
        if session.snap.nodes.values().any(|n| n.entry.id == entry.id) {
            entry.id = fsx::new_id();
        }
        let abs = self.layout.locate(&path, true)?;
        self.check_writable(&path)?;
        if path != item.path {
            self.layout.mark_restoring(item, &path)?;
        }
        fsx::rename_noreplace(&item.content, &abs).map_err(|source| match source.kind() {
            io::ErrorKind::AlreadyExists => Error::Exists(format!(
                "原位置已有文件 {}，没有覆盖，回收站里的内容也没动。可另外指定文件名恢复",
                printable(&path.in_project())
            )),
            _ => Error::Io { context: format!("恢复到 {} 失败", printable(&abs.display().to_string())), source },
        })?;
        fsx::checkpoint("restored");
        let node = self.commit(&mut session, None, path, entry)?;
        self.layout.remove_trash_dir(&item.id);
        Ok(self.info(&node))
    }

    // ---- 永久删除 ----

    /// 命令行没有这些功能；万一有人接上，也在这里挡住。
    pub(crate) fn only_human(&self, what: &str) -> Result<()> {
        if self.caller.agent { Err(Error::Denied(format!("{what}只能由用户在界面上操作"))) } else { Ok(()) }
    }

    /// 清理旧版本会删多少、释放多少。只看不删。
    pub fn plan_cleanup(&self) -> Result<Cleanup> {
        self.only_human("永久删除")?;
        let session = self.begin()?;
        Ok(self.cleanup(&session, Timestamp::now())?.0)
    }

    /// 按用户确认过的数字清理。之后情况有变就不执行，要重新确认。
    pub fn clean_versions(&self, confirmed: &Cleanup) -> Result<()> {
        self.only_human("永久删除")?;
        let session = self.begin()?;
        let (now, gone) = self.cleanup(&session, confirmed.at())?;
        if !now.same_plan(confirmed) {
            return Err(Error::Busy("确认期间旧版本有变化，什么都没有删。请重新查看数量后再确认".into()));
        }
        now.run(&self.layout, &gone)
    }

    fn cleanup(&self, session: &Session, at: Timestamp) -> Result<(Cleanup, Vec<(String, u64)>)> {
        let entries = || session.snap.nodes.values().map(|n| &n.entry);
        let current = session.snap.all_entries().map(|e| e.hash.clone()).collect();
        let trashed: HashSet<String> = self.layout.trash()?.0.into_iter().map(|t| t.record.entry.id).collect();
        let live = entries().map(|e| e.id.clone()).filter(|id| !trashed.contains(id)).collect();
        cleanup::plan(&self.layout, &live, &current, at)
    }

    /// 永久删除回收站里的这些条目和它们的旧版本，无法恢复。读不出来的条目不在其中，也不受影响。
    pub fn purge_trash(&self, trash_ids: &[String]) -> Result<Purged> {
        self.only_human("永久删除")?;
        let session = self.begin()?;
        let (items, _) = self.layout.trash()?;
        let (chosen, others): (Vec<&TrashItem>, Vec<&TrashItem>) =
            items.iter().partition(|t| t.present && trash_ids.contains(&t.id));
        let alive = session.snap.all_entries().chain(others.iter().map(|t| &t.record.entry));
        let alive = alive.map(|e| e.id.clone()).collect();
        let current = session.snap.all_entries().map(|e| e.hash.clone()).collect();
        cleanup::purge(&self.layout, &chosen, &alive, &current)
    }

    // ---- 维护 ----

    /// 任务的记录读不出来时，标签和来源可能只有索引里还有，重建时要带过去。
    fn unreadable_rows(&self) -> Vec<(String, Entry)> {
        // 索引自己坏了就没有可带的。
        let rows = Index::open(&self.index_file).and_then(|index| index.rows()).unwrap_or_default();
        let mut unreadable = HashMap::new();
        rows.into_iter()
            .filter(|(path, _)| {
                let Some(task) = StorePath::parse(path).map(|p| p.task_key()) else { return false };
                *unreadable
                    .entry(task)
                    .or_insert_with_key(|task| fsx::read_json::<TaskMeta>(&self.layout.meta_path(task)).is_err())
            })
            .map(|(path, row)| (path, row.entry))
            .collect()
    }

    /// 丢掉索引，按存放路径里的内容重建。受“查看”控制；索引缺失或损坏时的自动重建不经过这里。
    pub fn reindex(&self) -> Result<Reindexed> {
        self.check_switch(Action::View)?;
        let lock = self.layout.lock()?;
        let kept = self.unreadable_rows();
        Index::delete(&self.index_file)?;
        if !kept.is_empty() {
            let index = Index::open(&self.index_file)?;
            index.begin()?;
            for (path, entry) in &kept {
                index.keep(path, entry)?;
            }
            index.commit()?;
        }
        let session = self.begin_locked(lock)?;
        Ok(Reindexed {
            files: session.snap.nodes.values().filter(|n| self.can_view(&n.path.project)).count(),
            unreadable_trash: self.visible_broken(self.layout.trash()?.1, None),
            warnings: self.visible_warnings(session),
        })
    }
}

fn just_changed(node: &Node) -> Error {
    Error::Busy(format!("{} 刚被其他软件修改，没有写入，请重试", printable(&node.path.in_project())))
}

fn trash_entry(id: &str, record: &TrashRecord, path: &StorePath) -> TrashEntry {
    TrashEntry {
        trash_id: id.to_owned(),
        file: record.entry.id.clone(),
        client: path.project.client.clone(),
        project: path.project.name.clone(),
        original: path.in_project(),
        name: path.name().to_owned(),
        size: record.entry.size,
        tags: record.entry.tags.clone(),
        deleted_at: record.deleted_at,
        deleted_by: record.deleted_by.clone(),
    }
}

fn clean_tags(tags: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for tag in tags.iter().map(|t| t.trim()) {
        let bad = tag.is_empty() || tag.chars().count() > 64 || tag.contains([',', '，']);
        if bad || tag.chars().any(char::is_control) {
            return Err(Error::Invalid(format!("标签 {tag:?} 不可用：要在 1 到 64 个字之间，不能有逗号或控制字符")));
        }
        if !out.iter().any(|t| t == tag) {
            out.push(tag.to_owned());
        }
    }
    Ok(out)
}

/// 复制期间原文件又变了就不删，免得丢掉新内容。
fn remove_source(path: &Path, copied: Stat) -> Result<(), String> {
    let now = fs::symlink_metadata(path).map_err(|e| format!("原文件没有删除：{e}"))?;
    if Stat::from(&now) != copied {
        return Err("原文件在复制期间又有改动，没有删除".into());
    }
    fs::remove_file(path).map_err(|e| format!("原文件没有删除：{e}"))
}

fn matching_lines(text: &str, terms: &[&str]) -> Vec<(usize, String)> {
    const MAX_LINES: usize = 3;
    let terms: Vec<String> = terms.iter().map(|t| t.to_lowercase()).collect();
    text.lines()
        .enumerate()
        .filter_map(|(i, line)| {
            let lower = line.to_lowercase();
            let at = terms.iter().filter_map(|t| lower.find(t.as_str())).min()?;
            Some((i + 1, excerpt(line, lower[..at].chars().count())))
        })
        .take(MAX_LINES)
        .collect()
}

/// 很长的行只取匹配处附近。
fn excerpt(line: &str, at: usize) -> String {
    const WIDTH: usize = 160;
    let start = at.saturating_sub(40);
    let mut out: String = line.chars().skip(start).take(WIDTH).collect();
    if start > 0 {
        out.insert(0, '…');
    }
    if line.chars().count() > start + WIDTH {
        out.push('…');
    }
    out.trim().to_owned()
}

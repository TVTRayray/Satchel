//! 中间一栏显示哪些文件：位置、筛选、搜索结果，以及导航里的条目。与窗口无关。

use gpui_kit::{Pixels, px};
use jiff::{Span, Timestamp, Zoned};
use satchel_core::{FileInfo, Filter, Overview, ProjectName, Scope, SearchResult, Usage, is_under};
use std::collections::{BTreeMap, BTreeSet};

/// 导航里选中的位置。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Place {
    #[default]
    All,
    Client(String),
    Project(ProjectName),
    Task(ProjectName, String),
}

impl Place {
    /// 这个文件所在的任务。
    pub fn of(file: &FileInfo) -> Place {
        match ProjectName::new(&file.client, &file.project) {
            Ok(project) => Place::Task(project, file.task.clone()),
            Err(_) => Place::All,
        }
    }

    /// 选中了哪个项目、哪个任务。
    pub fn parts(&self) -> (Option<ProjectName>, Option<String>) {
        let task = if let Place::Task(_, task) = self { Some(task.clone()) } else { None };
        (self.project().cloned(), task)
    }

    pub fn project(&self) -> Option<&ProjectName> {
        match self {
            Place::Project(p) | Place::Task(p, _) => Some(p),
            _ => None,
        }
    }

    /// 相对存放路径的位置；全部文件为空。
    fn path(&self) -> String {
        match self {
            Place::All => String::new(),
            Place::Client(c) => c.clone(),
            Place::Project(p) => p.to_string(),
            Place::Task(p, t) => format!("{p}/{t}"),
        }
    }

    /// 这里整个读不了时，是哪个目录、什么原因。
    pub fn sealed<'a>(&self, overview: &'a Overview) -> Option<(&'a str, &'a str)> {
        let here = self.path();
        overview.sealed.iter().find(|(dir, _)| is_under(&here, dir)).map(|(dir, why)| (dir.as_str(), why.as_str()))
    }

    /// 这里面有一部分读不了时，第一处是哪个目录、什么原因。
    pub fn partly_sealed<'a>(&self, overview: &'a Overview) -> Option<(&'a str, &'a str)> {
        let here = self.path();
        let inside = |dir: &str| here.is_empty() || is_under(dir, &here);
        overview.sealed.iter().find(|(dir, _)| inside(dir)).map(|(dir, why)| (dir.as_str(), why.as_str()))
    }

    pub fn title(&self) -> String {
        match self {
            Place::All => "全部文件".into(),
            Place::Client(c) => c.clone(),
            Place::Project(p) => p.name.clone(),
            Place::Task(_, t) => t.clone(),
        }
    }

    pub fn subtitle(&self) -> String {
        match self {
            Place::All => "所有客户和项目，最近修改的在前".into(),
            Place::Client(_) => "这个客户的全部项目".into(),
            Place::Project(p) => p.client.clone(),
            Place::Task(p, _) => format!("{} / {}", p.client, p.name),
        }
    }

    pub fn search_label(&self, everywhere: bool) -> String {
        match self {
            _ if everywhere => "全部项目".into(),
            Place::All => "全部项目".into(),
            Place::Client(c) => c.clone(),
            Place::Project(p) | Place::Task(p, _) => format!("{} / {}", p.client, p.name),
        }
    }

    pub fn narrow_label(&self) -> &'static str {
        if matches!(self, Place::Client(_)) { "只搜当前客户" } else { "只搜当前项目" }
    }

    /// 位置已经不存在时，退到还在的上一级。
    pub fn settle(&mut self, overview: &Overview) {
        loop {
            let exists = match self {
                Place::All => true,
                Place::Client(c) => projects(overview).iter().any(|p| &p.client == c),
                Place::Project(p) => projects(overview).contains(p),
                Place::Task(p, t) => tasks(overview, p).contains(t),
            };
            if exists {
                return;
            }
            *self = match std::mem::take(self) {
                Place::Task(p, _) => Place::Project(p),
                Place::Project(p) => Place::Client(p.client),
                _ => Place::All,
            };
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Period {
    #[default]
    All,
    Today,
    Days(i32),
}

impl Period {
    pub const ALL: [Period; 5] = [Period::All, Period::Today, Period::Days(7), Period::Days(30), Period::Days(90)];

    pub fn label(self) -> &'static str {
        match self {
            Period::All => "不限时间",
            Period::Today => "今天",
            Period::Days(7) => "最近 7 天",
            Period::Days(30) => "最近 30 天",
            Period::Days(_) => "最近 90 天",
        }
    }

    fn since(self, now: &Zoned) -> Option<Timestamp> {
        match self {
            Period::All => None,
            Period::Today => now.start_of_day().ok().map(|z| z.timestamp()),
            Period::Days(n) => now.checked_sub(Span::new().days(n)).ok().map(|z| z.timestamp()),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SortOrder {
    #[default]
    ChangedDesc,
    NameAsc,
    SizeDesc,
    AddedDesc,
    SourceAsc,
}

impl SortOrder {
    pub const ALL: [SortOrder; 5] =
        [SortOrder::ChangedDesc, SortOrder::NameAsc, SortOrder::SizeDesc, SortOrder::AddedDesc, SortOrder::SourceAsc];

    pub fn label(self) -> &'static str {
        match self {
            SortOrder::ChangedDesc => "最近修改",
            SortOrder::NameAsc => "文件名",
            SortOrder::SizeDesc => "文件大小",
            SortOrder::AddedDesc => "存入时间",
            SortOrder::SourceAsc => "来源",
        }
    }
}

/// 列表的条件。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    pub place: Place,
    pub usage: Option<Usage>,
    /// 要同时带有这些标签。
    pub tags: Vec<String>,
    pub period: Period,
    /// 按来源筛选。
    pub source: Option<String>,
    pub sort: SortOrder,
}

impl Query {
    /// 收在“筛选”菜单里的条件有几个。
    pub fn extra_filters(&self) -> usize {
        self.tags.len() + usize::from(self.period != Period::All) + usize::from(self.source.is_some())
    }

    pub fn clear_extra(&mut self) {
        self.tags.clear();
        self.period = Period::All;
        self.source = None;
    }

    pub fn toggle_tag(&mut self, tag: &str) {
        match self.tags.iter().position(|t| t == tag) {
            Some(i) => _ = self.tags.remove(i),
            None => self.tags.push(tag.to_owned()),
        }
    }

    pub fn accepts_extra(&self, file: &FileInfo) -> bool {
        self.source.as_ref().is_none_or(|s| &file.source == s)
    }

    /// 当前位置里用到的来源和文件数，多的在前。
    pub fn sources_here(&self, overview: &Overview) -> Vec<(String, usize)> {
        let here = self.place_filter(&self.place);
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        if let Some(selected) = &self.source {
            counts.insert(selected.as_str(), 0);
        }
        for file in overview.files.iter().filter(|f| here.accepts(f)) {
            *counts.entry(file.source.as_str()).or_default() += 1;
        }
        let mut sources: Vec<_> = counts.into_iter().map(|(s, n)| (s.to_owned(), n)).collect();
        sources.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        sources
    }

    pub fn filter(&self) -> Filter {
        let mut filter = self.place_filter(&self.place);
        filter.usage = self.usage;
        filter.tags = self.tags.clone();
        filter.since = self.period.since(&Zoned::now());
        filter
    }

    /// 搜索范围是整个项目，不限于当前任务。
    pub fn search_filter(&self, everywhere: bool) -> Filter {
        let place = match &self.place {
            _ if everywhere => Place::All,
            Place::Task(p, _) => Place::Project(p.clone()),
            other => other.clone(),
        };
        Filter {
            scope: self.place_filter(&place).scope,
            client: self.place_filter(&place).client,
            task: None,
            ..self.filter()
        }
    }

    fn place_filter(&self, place: &Place) -> Filter {
        let mut filter = Filter { scope: Scope::All, ..Filter::default() };
        match place {
            Place::All => {}
            Place::Client(c) => filter.client = Some(c.clone()),
            Place::Project(p) => filter.scope = Scope::Project(p.clone()),
            Place::Task(p, t) => {
                filter.scope = Scope::Project(p.clone());
                filter.task = Some(t.clone());
            }
        }
        filter
    }

    /// 当前位置里用到的标签和文件数，多的在前。已选中的即使没有文件也列出，才能取消。
    pub fn tags_here(&self, overview: &Overview) -> Vec<(String, usize)> {
        let here = self.place_filter(&self.place);
        let mut counts: BTreeMap<&str, usize> = self.tags.iter().map(|t| (t.as_str(), 0)).collect();
        for tag in overview.files.iter().filter(|f| here.accepts(f)).flat_map(|f| &f.tags) {
            *counts.entry(tag).or_default() += 1;
        }
        let mut tags: Vec<_> = counts.into_iter().map(|(t, n)| (t.to_owned(), n)).collect();
        tags.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        tags
    }
}

pub struct Row {
    pub file: FileInfo,
    /// 来自搜索。
    pub found: bool,
    /// 命中的行号和内容。
    pub lines: Vec<(usize, String)>,
}

impl Row {
    pub fn height(&self) -> Pixels {
        px(if self.found { 56. + 20. * self.lines.len() as f32 + 6. } else { 56. })
    }

    /// 正文里命中的第一个词，打开后在文件里接着找它。
    pub fn first_match(&self, terms: &[String]) -> Option<String> {
        let line = self.lines.first()?.1.to_lowercase();
        terms.iter().find(|t| line.contains(&t.to_lowercase())).cloned()
    }
}

/// 列表现在的内容。
#[derive(Default)]
pub struct Listing {
    pub query: Query,
    pub rows: Vec<Row>,
    /// 产生这些行的搜索词，浏览时为空。
    pub terms: Vec<String>,
    pub total: usize,
    /// 只索引了开头的大文件数。
    pub partial: usize,
}

impl Listing {
    /// 搜索最多列出多少个。
    pub const LIMIT: usize = 200;

    pub fn clear(&mut self) {
        self.rows.clear();
        self.total = 0;
    }

    pub fn browse(&mut self, overview: &Overview) {
        let filter = self.query.filter();
        let mut files: Vec<FileInfo> =
            overview.files.iter().filter(|f| filter.accepts(f) && self.query.accepts_extra(f)).cloned().collect();
        match self.query.sort {
            SortOrder::ChangedDesc => files.sort_by(|a, b| b.changed_at.cmp(&a.changed_at).then(a.name.cmp(&b.name))),
            SortOrder::NameAsc => {
                files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.name.cmp(&b.name)))
            }
            SortOrder::SizeDesc => files.sort_by(|a, b| b.size.cmp(&a.size).then(a.name.cmp(&b.name))),
            SortOrder::AddedDesc => files.sort_by(|a, b| b.added_at.cmp(&a.added_at).then(a.name.cmp(&b.name))),
            SortOrder::SourceAsc => files.sort_by(|a, b| a.source.cmp(&b.source).then(b.changed_at.cmp(&a.changed_at))),
        }
        self.rows = files.into_iter().map(|file| Row { file, found: false, lines: Vec::new() }).collect();
        self.total = self.rows.len();
        self.terms.clear();
    }

    pub fn found(&mut self, terms: Vec<String>, result: SearchResult) {
        self.partial = result.partially_indexed.len();
        self.rows = result
            .hits
            .into_iter()
            .filter(|h| self.query.accepts_extra(&h.file))
            .map(|h| Row { file: h.file, found: true, lines: h.lines })
            .collect();
        self.total = if self.query.source.is_some() { self.rows.len() } else { result.total };
        self.terms = terms;
    }

    pub fn position(&self, id: &str) -> Option<usize> {
        self.rows.iter().position(|r| r.file.id == id)
    }

    /// 文件在哪里。标题已经写明的部分不再重复；搜索结果总是写全。
    pub fn location(&self, file: &FileInfo) -> Option<String> {
        if !self.terms.is_empty() {
            return Some(format!("{} / {} / {}", file.client, file.project, file.task));
        }
        match self.query.place {
            Place::All => Some(format!("{} / {} / {}", file.client, file.project, file.task)),
            Place::Client(_) => Some(format!("{} / {}", file.project, file.task)),
            Place::Project(_) => Some(file.task.clone()),
            Place::Task(..) => None,
        }
    }
}

/// 正在进行的搜索。
#[derive(Default)]
pub struct Finder {
    pub terms: Vec<String>,
    /// 不限于当前项目。
    pub everywhere: bool,
    pub running: bool,
    /// 条件每变一次加一，旧结果据此丢弃。
    pub generation: u64,
    pub failed: Option<String>,
}

impl Finder {
    pub fn active(&self) -> bool {
        !self.terms.is_empty()
    }

    pub fn stop(&mut self) {
        self.generation += 1;
        self.failed = None;
        self.everywhere = false;
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct NavItem {
    pub place: Place,
    pub label: String,
    pub count: usize,
    pub expandable: bool,
    pub expanded: bool,
}

/// 登记过的项目，加上有任务目录但没登记的，免得里面的文件找不到。
fn projects(overview: &Overview) -> BTreeSet<ProjectName> {
    let registered = overview.projects.iter().map(|p| &p.name);
    let broken = overview.broken_projects.iter().map(|b| &b.name);
    registered.chain(broken).chain(overview.tasks.iter().map(|(p, _)| p)).cloned().collect()
}

fn tasks(overview: &Overview, project: &ProjectName) -> Vec<String> {
    overview.tasks.iter().filter(|(p, _)| p == project).map(|(_, t)| t.clone()).collect()
}

/// 客户、项目，以及当前项目的任务（默认展开当前项目）。
#[cfg_attr(not(test), allow(dead_code))]
pub fn nav_items(overview: &Overview, here: &Place) -> Vec<NavItem> {
    nav_items_tree(overview, here, &BTreeSet::new(), &BTreeSet::new(), &BTreeSet::new(), "")
}

/// 支持客户折叠、多项目同时展开、当前项目手动折叠以及树内快速过滤的导航条目。
pub fn nav_items_tree(
    overview: &Overview,
    here: &Place,
    collapsed_clients: &BTreeSet<String>,
    expanded_projects: &BTreeSet<ProjectName>,
    collapsed_projects: &BTreeSet<ProjectName>,
    filter: &str,
) -> Vec<NavItem> {
    let mut by_client: BTreeMap<&str, usize> = BTreeMap::new();
    let mut by_project: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    let mut by_task: BTreeMap<(&str, &str, &str), usize> = BTreeMap::new();
    for f in &overview.files {
        *by_client.entry(&f.client).or_default() += 1;
        *by_project.entry((&f.client, &f.project)).or_default() += 1;
        *by_task.entry((&f.client, &f.project, &f.task)).or_default() += 1;
    }
    let q = filter.trim().to_lowercase();
    let filtering = !q.is_empty();
    let mut items = vec![NavItem {
        place: Place::All,
        label: "全部文件".into(),
        count: overview.files.len(),
        expandable: false,
        expanded: false,
    }];
    let mut by_client_projects: BTreeMap<String, Vec<ProjectName>> = BTreeMap::new();
    for project in projects(overview) {
        by_client_projects.entry(project.client.clone()).or_default().push(project);
    }
    for (client_name, client_projects) in by_client_projects {
        let client_matches = !filtering || client_name.to_lowercase().contains(&q);
        let mut child_items = Vec::new();
        let client_collapsed = !filtering && collapsed_clients.contains(&client_name);
        for project in client_projects {
            let proj_tasks = tasks(overview, &project);
            let proj_matches = client_matches || project.name.to_lowercase().contains(&q);
            let matching_tasks: Vec<String> =
                proj_tasks.iter().filter(|t| proj_matches || t.to_lowercase().contains(&q)).cloned().collect();
            if filtering && !proj_matches && matching_tasks.is_empty() {
                continue;
            }
            let has_tasks = !proj_tasks.is_empty();
            let auto_open = here.project() == Some(&project) && !collapsed_projects.contains(&project);
            let expanded = has_tasks && (filtering || auto_open || expanded_projects.contains(&project));
            let count = by_project.get(&(project.client.as_str(), project.name.as_str())).copied().unwrap_or(0);
            child_items.push(NavItem {
                place: Place::Project(project.clone()),
                label: project.name.clone(),
                count,
                expandable: has_tasks,
                expanded,
            });
            if expanded {
                let shown_tasks = if filtering && !proj_matches { matching_tasks } else { proj_tasks };
                for task in shown_tasks {
                    let count = by_task
                        .get(&(project.client.as_str(), project.name.as_str(), task.as_str()))
                        .copied()
                        .unwrap_or(0);
                    child_items.push(NavItem {
                        place: Place::Task(project.clone(), task.clone()),
                        label: task,
                        count,
                        expandable: false,
                        expanded: false,
                    });
                }
            }
        }
        if filtering && !client_matches && child_items.is_empty() {
            continue;
        }
        let count = by_client.get(client_name.as_str()).copied().unwrap_or(0);
        items.push(NavItem {
            place: Place::Client(client_name.clone()),
            label: client_name,
            count,
            expandable: true,
            expanded: !client_collapsed,
        });
        if !client_collapsed {
            items.extend(child_items);
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn name(text: &str) -> ProjectName {
        text.parse().unwrap()
    }

    fn file(at: &str, tags: &[&str], days_ago: i32) -> FileInfo {
        let parts: Vec<&str> = at.split('/').collect();
        let time = Zoned::now().checked_sub(Span::new().days(days_ago)).unwrap().timestamp();
        FileInfo {
            id: at.into(),
            client: parts[0].into(),
            project: parts[1].into(),
            task: parts[2].into(),
            usage: Some(Usage::Document),
            name: parts[3].into(),
            path: PathBuf::from("/s").join(at),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            source: "Claude".into(),
            added_at: time,
            changed_at: time,
            changed_by: "Claude".into(),
            size: 1,
            revision: String::new(),
            keeps_versions: true,
        }
    }

    fn overview() -> Overview {
        Overview {
            root: "/s".into(),
            projects: vec![],
            broken_projects: vec![],
            tasks: [("甲方/报表", "日报"), ("甲方/报表", "空任务"), ("甲方/公共", "设计"), ("乙方/接口", "能耗")]
                .map(|(p, t)| (name(p), t.into()))
                .into(),
            files: vec![
                file("甲方/报表/日报/a.md", &["报表", "待执行"], 0),
                file("甲方/报表/日报/b.md", &["报表"], 10),
                file("甲方/公共/设计/c.md", &[], 40),
                file("乙方/接口/能耗/d.md", &["接口"], 200),
            ],
            trash: vec![],
            unreadable_trash: vec![],
            sealed: BTreeMap::new(),
            warnings: vec![],
            alerts: vec![],
        }
    }

    fn names(query: Query) -> Vec<String> {
        let mut listing = Listing { query, ..Listing::default() };
        listing.browse(&overview());
        listing.rows.into_iter().map(|r| r.file.name).collect()
    }

    #[test]
    fn places_and_filters_combine() {
        let at = |place: Place| Query { place, ..Query::default() };
        assert_eq!(names(Query::default()).len(), 4);
        assert_eq!(names(at(Place::Client("甲方".into()))), ["a.md", "b.md", "c.md"]);
        assert_eq!(names(at(Place::Project(name("甲方/公共")))), ["c.md"]);
        assert!(names(at(Place::Task(name("甲方/报表"), "空任务".into()))).is_empty());
        assert_eq!(names(Query { period: Period::Today, ..Query::default() }), ["a.md"]);
        assert_eq!(names(Query { period: Period::Days(30), ..Query::default() }), ["a.md", "b.md"]);
        assert_eq!(names(Query { tags: vec!["报表".into(), "待执行".into()], ..Query::default() }), ["a.md"]);
        assert!(names(Query { usage: Some(Usage::Input), ..Query::default() }).is_empty());
    }

    #[test]
    fn search_covers_the_project_unless_widened() {
        let query = Query { place: Place::Task(name("甲方/报表"), "日报".into()), ..Query::default() };
        let filter = query.search_filter(false);
        assert!(matches!(&filter.scope, Scope::Project(p) if p == &name("甲方/报表")) && filter.task.is_none());
        let filter = query.search_filter(true);
        assert!(matches!(filter.scope, Scope::All) && filter.client.is_none());
    }

    #[test]
    fn navigation_expands_only_the_current_project() {
        let labels = |here: &Place| -> Vec<(String, usize)> {
            nav_items(&overview(), here).into_iter().map(|i| (i.label, i.count)).collect()
        };
        let plain = labels(&Place::All);
        assert_eq!(plain[0], ("全部文件".into(), 4));
        assert_eq!(plain.len(), 6, "两个客户、三个项目：{plain:?}");
        let expanded = labels(&Place::Project(name("甲方/报表")));
        assert!(expanded.contains(&("日报".into(), 2)) && expanded.contains(&("空任务".into(), 0)));
        assert!(!expanded.iter().any(|(l, _)| l == "能耗"));
        // 当前选中的项目也能手动折叠。
        let collapsed: BTreeSet<ProjectName> = [name("甲方/报表")].into();
        let folded = nav_items_tree(
            &overview(),
            &Place::Project(name("甲方/报表")),
            &BTreeSet::new(),
            &BTreeSet::new(),
            &collapsed,
            "",
        );
        assert!(!folded.iter().any(|i| i.label == "日报"));
    }

    #[test]
    fn vanished_places_fall_back() {
        let mut place = Place::Task(name("甲方/报表"), "没有了".into());
        place.settle(&overview());
        assert_eq!(place, Place::Project(name("甲方/报表")));
        let mut place = Place::Project(name("丙方/没有"));
        place.settle(&overview());
        assert_eq!(place, Place::All);
    }

    #[test]
    fn chosen_tags_stay_listed() {
        let query = Query { tags: vec!["旧标签".into()], ..Query::default() };
        let tags = query.tags_here(&overview());
        assert_eq!(tags[0], ("报表".into(), 2));
        assert!(tags.contains(&("旧标签".into(), 0)));
    }
}

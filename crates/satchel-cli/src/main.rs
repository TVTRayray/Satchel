//! `satchel` 命令行。只负责解析参数和输出，规则都在 satchel-core。

mod args;

use args::*;
use clap::Parser;
use jiff::{
    Timestamp, ToSpan,
    civil::{Date, DateTime},
    tz::TimeZone,
};
use satchel_core::*;
use serde_json::{Value, json};
use std::{
    env,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

/// 超过这个大小的文本要加 `--raw` 才输出。
const READ_LIMIT: u64 = 5 * 1024 * 1024;
/// 文字输出时最多显示多少条提示，免得整个目录被删时刷屏。
const MAX_ALERTS: usize = 20;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    let (result, alerts) = match open(&cli.by) {
        Ok(satchel) => {
            let result = run(&satchel, cli.command);
            // 成功或失败都要取：扫描可能已经发现了事情。
            let alerts = satchel.take_alerts().unwrap_or_else(|e| {
                vec![Warning { path: String::new(), message: format!("有提示没能取出：{e}"), urgent: true }]
            });
            (result, alerts)
        }
        Err(e) => (Err(e.into()), Vec::new()),
    };
    let code = match result {
        Ok(output) => {
            let printed = output.print(json);
            if !alerts.is_empty() {
                report_problems(json, None, &alerts);
            }
            match printed {
                Err(e) if e.kind() != io::ErrorKind::BrokenPipe => {
                    eprintln!("输出失败：{e}");
                    1
                }
                _ => 0,
            }
        }
        Err(failure) => {
            report_problems(json, Some(&failure), &alerts);
            exit_code(&failure.error)
        }
    };
    ExitCode::from(code)
}

/// JSON 的键总按字母排列。和界面一起编译时 GPUI 会打开 serde_json 的 `preserve_order`，不排就会跟着编译方式变。
fn sorted(mut value: Value) -> Value {
    value.sort_all_objects();
    value
}

/// 错误和提示都写到标准错误。JSON 模式下合成一个对象，方便解析。
fn report_problems(json: bool, failure: Option<&Failure>, alerts: &[Warning]) {
    if json {
        let mut value = json!({});
        if let Some(Failure { error, completed }) = failure {
            value["error"] = json!({ "code": error.code(), "message": error.to_string() });
            if let Some(completed) = completed {
                value["completed"] = completed.1.clone();
            }
        }
        if !alerts.is_empty() {
            value["warnings"] = warnings_json(alerts);
        }
        eprintln!("{}", sorted(value));
        return;
    }
    for alert in alerts.iter().take(MAX_ALERTS) {
        eprintln!("{}", warning_text(alert));
    }
    if alerts.len() > MAX_ALERTS {
        eprintln!("提示：还有 {} 条同类提示没有显示；加 --json 可看到全部", alerts.len() - MAX_ALERTS);
    }
    if let Some(Failure { error, completed }) = failure {
        if let Some(completed) = completed {
            eprintln!("下面这些已经完成，之后停止：\n{}", completed.0);
        }
        // 错误信息本身可以有多行，每行里的控制字符仍要转义。
        let message: Vec<String> = error.to_string().lines().map(printable).collect();
        eprintln!("错误：{}", message.join("\n"));
    }
}

fn open(by: &str) -> Result<Satchel> {
    let caller = Caller::agent(by)?;
    Satchel::open(caller, Some(&current_dir()?))
}

fn current_dir() -> Result<PathBuf> {
    env::current_dir().map_err(|source| Error::Io { context: "取不到当前目录".into(), source })
}

struct Failure {
    error: Error,
    /// 出错之前已经完成的部分，例如一次处理多个文件时。
    completed: Option<Box<(String, Value)>>,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Failure {
        Failure { error, completed: None }
    }
}

fn exit_code(e: &Error) -> u8 {
    match e {
        Error::Denied(_) => 3,
        Error::Conflict { .. } | Error::Exists(_) => 4,
        Error::NotFound(_) | Error::Ambiguous(_) => 5,
        Error::ConfigMissing(_) | Error::Config(_) | Error::BadRoot(_) | Error::NotRegistered(_) => 6,
        _ => 1,
    }
}

enum Output {
    /// 同一结果的两种写法；文字末尾不带换行。
    Report(String, Value),
    /// 一行一条的列表。附注写到标准错误，不混进记录；JSON 里已经包含同样的信息。
    Listing {
        records: String,
        notes: String,
        value: Value,
    },
    /// 文件内容，原样输出，不补换行。
    Content(String, Value),
    Raw(Box<dyn io::Read>),
}

impl Output {
    fn print(self, json: bool) -> io::Result<()> {
        let mut out = io::stdout().lock();
        match self {
            Output::Report(_, value) | Output::Listing { value, .. } | Output::Content(_, value) if json => {
                writeln!(out, "{:#}", sorted(value))?
            }
            Output::Report(text, _) => writeln!(out, "{text}")?,
            Output::Listing { records, notes, .. } => {
                writeln!(out, "{records}")?;
                out.flush()?;
                if !notes.is_empty() {
                    eprintln!("{}", notes.trim_start());
                }
            }
            Output::Content(text, _) => out.write_all(text.as_bytes())?,
            Output::Raw(mut from) => {
                io::copy(&mut from, &mut out)?;
            }
        }
        out.flush()
    }
}

fn run(satchel: &Satchel, command: Command) -> Result<Output, Failure> {
    match command {
        Command::Status => Ok(status(satchel)?),
        Command::Project(ProjectCommand::List) => {
            let Projects { projects, broken, hidden_broken } = satchel.projects()?;
            let text = lines(projects.iter().map(project_text), "没有可以列出的登记");
            let projects: Vec<Value> = projects.iter().map(project_json).collect();
            Ok(Output::Listing {
                records: text,
                notes: broken_projects_text(&broken, hidden_broken),
                value: json!({
                    "projects": projects,
                    "broken": broken_projects_json(&broken),
                    "hidden_broken": hidden_broken,
                }),
            })
        }
        Command::Project(ProjectCommand::Register(a)) => {
            let repos = match (a.repo.is_empty(), a.no_repo) {
                (true, false) => vec![current_dir()?],
                _ => a.repo,
            };
            let project = satchel.register(&Registration { client: Some(a.client), name: a.name, repos })?;
            let mut text = format!("已登记 {}", project_text(&project));
            let mut value = project_json(&project);
            if a.pre_commit {
                let mut notes = Vec::new();
                for repo in &project.repos {
                    match satchel.set_hook(&repo.dir, true) {
                        Ok(note) => notes.extend(note),
                        // 登记已经做成了，说清楚只差这一步。
                        Err(error) => return Err(Failure { error, completed: Some(Box::new((text, value))) }),
                    }
                }
                text.push_str("，提交前检查已装好");
                value["pre_commit"] = json!(true);
                if !notes.is_empty() {
                    text.push_str(&format!("。{}", notes.join("；")));
                    value["notes"] = json!(notes);
                }
            }
            Ok(Output::Report(text, value))
        }
        Command::Add(a) => add(satchel, a),
        Command::List(a) => {
            let files = satchel.list(&filter(a)?)?;
            let text = lines(files.iter().map(file_line), "没有符合条件的文件");
            Ok(Output::Report(text, json!({ "files": files })))
        }
        Command::Search(a) => Ok(search(satchel, a)?),
        Command::Read(a) => Ok(read(satchel, a)?),
        Command::Path(a) => {
            let file = satchel.locate(&target(a))?;
            Ok(Output::Report(file.path.display().to_string(), json!(file)))
        }
        Command::Write(a) => {
            let target = edit_target(a.edit);
            let done = with_input(&a.from, |input| satchel.write(&target, input))?;
            Ok(changed("已修改", done))
        }
        Command::Mv(a) => {
            let to = Destination { project: None, task: a.task, usage: a.usage, name: a.name };
            Ok(changed("已移动", satchel.relocate(&edit_target(a.edit), &to)?))
        }
        Command::Tag(a) => Ok(changed("标签已更新", satchel.tag(&edit_target(a.edit), &a.add, &a.remove)?)),
        Command::Rm(a) => {
            let targets = a.files.into_iter().map(|file| Target { file, project: a.project.clone(), expected: None });
            each(targets.collect(), |t| satchel.delete(t), deleted)
        }
        Command::Versions(a) => Ok(versions(satchel, a)?),
        Command::Revert(a) => Ok(changed("已恢复", satchel.revert(&edit_target(a.edit), a.to)?)),
        Command::Trash(a) => {
            let TrashList { entries, unreadable } = satchel.trash(&scope(a.project, a.all))?;
            let text = lines(
                entries.iter().map(|e| {
                    format!(
                        "{}  {}  {:>9}  {}/{}/{}  {}",
                        e.trash_id,
                        time(e.deleted_at),
                        size(e.size),
                        printable(&e.client),
                        printable(&e.project),
                        printable(&e.original),
                        printable(&e.deleted_by)
                    )
                }),
                if unreadable.is_empty() {
                    "回收站里没有文件"
                } else {
                    "回收站里没有读得出来的条目"
                },
            );
            Ok(Output::Listing {
                records: text,
                notes: unreadable_trash_text(&unreadable),
                value: json!({ "trash": entries, "unreadable": unreadable }),
            })
        }
        Command::Restore(a) => {
            let file = satchel.restore(&a.trash_id, a.name.as_deref())?;
            Ok(Output::Report(format!("已恢复 {}", location(&file)), json!(file)))
        }
        Command::Reindex => {
            let done = satchel.reindex()?;
            let mut text = format!("索引已重建，可查看的范围内有 {} 个文件", done.files);
            text.push_str(&unreadable_trash_text(&done.unreadable_trash));
            text.push_str(&warnings_text(&done.warnings));
            let value = json!({
                "files": done.files,
                "warnings": warnings_json(&done.warnings),
                "unreadable_trash": done.unreadable_trash,
            });
            Ok(Output::Report(text, value))
        }
    }
}

fn status(satchel: &Satchel) -> Result<Output> {
    let s = satchel.status()?;
    let p = s.permissions;
    let mark = |on: bool| if on { "开" } else { "关" };
    let mut text = format!(
        "当前项目：{}\n存放路径：{}\n配置文件：{}（只能由用户修改）\n\
         权限：新增 {}，查看 {}，修改 {}，删除 {}，跨项目访问 {}",
        match &s.current {
            Some(project) => project_text(project),
            None if !p.view => "认不出来（没有登记，或登记读不出来）".into(),
            None if s.broken_projects.is_empty() && s.hidden_broken_projects == 0 => {
                "没有登记（见 satchel project register --help）".into()
            }
            None => "认不出来（有登记文件损坏，见下）".into(),
        },
        s.root.display(),
        s.config.display(),
        mark(p.add),
        mark(p.view),
        mark(p.edit),
        mark(p.delete),
        mark(p.cross_project)
    );
    if !s.tasks.is_empty() {
        text.push_str(&format!("\n任务：{}", printable(&s.tasks.join("、"))));
    }
    text.push_str(&broken_projects_text(&s.broken_projects, s.hidden_broken_projects));
    text.push_str(&unreadable_trash_text(&s.unreadable_trash));
    text.push_str(&warnings_text(&s.warnings));
    let value = json!({
        "project": s.current.as_ref().map(project_json),
        "root": s.root,
        "config": s.config,
        "permissions": p,
        "tasks": s.tasks,
        "broken_projects": broken_projects_json(&s.broken_projects),
        "hidden_broken_projects": s.hidden_broken_projects,
        "unreadable_trash": s.unreadable_trash,
        "warnings": warnings_json(&s.warnings),
    });
    Ok(Output::Report(text, value))
}

fn add(satchel: &Satchel, a: AddArgs) -> Result<Output, Failure> {
    if a.files.len() > 1 && (a.name.is_some() || a.files.iter().any(|f| f == Path::new("-"))) {
        return Err(Error::Invalid("--name 和从标准输入读取只能用于单个文件".into()).into());
    }
    let new = NewFile {
        project: if a.shared { Some(satchel.shared_project()?) } else { a.project },
        task: a.task,
        usage: a.usage,
        name: a.name,
        tags: a.tags,
        remove_source: a.remove_source,
    };
    each(a.files, |path| with_input(path, |input| satchel.add(input, &new)), added)
}

fn added(done: &[Added]) -> (String, Value) {
    let text = done.iter().map(|added| {
        let kept = added.source_kept.as_ref().map(|k| format!("\n注意：{k}")).unwrap_or_default();
        format!("已存入 {}{kept}", location(&added.file))
    });
    (lines(text, ""), json!({ "added": done }))
}

fn deleted(done: &[TrashEntry]) -> (String, Value) {
    let text =
        done.iter().map(|e| format!("已移入回收站 {}（恢复：satchel restore {}）", printable(&e.original), e.trash_id));
    (lines(text, ""), json!({ "deleted": done }))
}

/// 逐个处理，出错即停，并交代前面哪些已经完成，免得调用方以为什么都没做。
fn each<T, R>(
    items: Vec<T>,
    act: impl Fn(&T) -> Result<R>,
    report: impl Fn(&[R]) -> (String, Value),
) -> Result<Output, Failure> {
    let mut done = Vec::new();
    for item in &items {
        match act(item) {
            Ok(result) => done.push(result),
            Err(error) => {
                return Err(Failure { error, completed: (!done.is_empty()).then(|| Box::new(report(&done))) });
            }
        }
    }
    let (text, value) = report(&done);
    Ok(Output::Report(text, value))
}

fn search(satchel: &Satchel, a: SearchArgs) -> Result<Output> {
    let found = satchel.search(&a.terms, &filter(a.filter)?, a.limit)?;
    let text = lines(
        found.hits.iter().map(|hit| {
            let matched =
                hit.lines.iter().map(|(n, line)| format!("\n    {n}: {}", printable(&line.replace('\t', " "))));
            file_line(&hit.file) + &matched.collect::<String>()
        }),
        "没有找到",
    );
    let mut notes = String::new();
    if found.total > found.hits.len() {
        notes.push_str(&format!("\n共 {} 个文件，只显示前 {} 个；可用 --limit 调整", found.total, found.hits.len()));
    }
    for path in &found.partially_indexed {
        notes.push_str(&format!(
            "\n注意：{} 太大，只搜索了开头 {}",
            printable(&path.display().to_string()),
            size(TEXT_INDEX_LIMIT as u64)
        ));
    }
    let hits: Vec<Value> = found
        .hits
        .iter()
        .map(|hit| {
            let mut value = json!(hit.file);
            value["lines"] = hit.lines.iter().map(|(n, line)| json!({ "line": n, "text": line })).collect();
            value
        })
        .collect();
    let value = json!({ "total": found.total, "hits": hits, "partially_indexed": found.partially_indexed });
    Ok(Output::Listing { records: text, notes, value })
}

fn read(satchel: &Satchel, a: ReadArgs) -> Result<Output> {
    let mut opened = satchel.read(&target(a.target), a.version)?;
    if a.raw {
        return Ok(Output::Raw(Box::new(opened.handle)));
    }
    let hint = format!("可加 --raw 原样输出，或直接打开 {}", printable(&opened.file.path.display().to_string()));
    if opened.size > READ_LIMIT {
        return Err(Error::Invalid(format!(
            "文件有 {}，超过 {}，没有输出。{hint}",
            size(opened.size),
            size(READ_LIMIT)
        )));
    }
    let Some((text, revision)) = opened.text(a.encoding.as_deref())? else {
        return Err(Error::Invalid(format!("“{}”不是文本。{hint}", printable(&opened.file.name))));
    };
    if text.lossy {
        eprintln!("注意：按 {} 解码时有无法识别的字节，已替换显示", text.encoding);
    }
    let mut value = json!(opened.file);
    value["version"] = json!(a.version);
    value["size"] = json!(opened.size);
    value["revision"] = json!(revision);
    value["encoding"] = json!(text.encoding);
    value["lossy"] = json!(text.lossy);
    value["content"] = json!(text.content);
    // 终端里补一个换行，免得提示符接在内容后面；重定向时与原文严格一致。
    let mut content = text.content;
    if io::stdout().is_terminal() && !content.ends_with('\n') {
        content.push('\n');
    }
    Ok(Output::Content(content, value))
}

fn versions(satchel: &Satchel, a: TargetArgs) -> Result<Output> {
    let v = satchel.versions(&target(a))?;
    let current =
        format!("当前      {}  {:>9}  {}", time(v.file.changed_at), size(v.file.size), printable(&v.file.changed_by));
    let old =
        v.versions.iter().rev().map(|r| {
            format!("第 {} 版  {}  {:>9}  {}", r.n, time(r.written_at), size(r.size), printable(&r.written_by))
        });
    let mut text = lines(std::iter::once(current).chain(old), "");
    if !v.file.keeps_versions {
        text.push_str("\n日志和超过 50 MB 的文件不留旧版本");
    } else if v.versions.is_empty() {
        text.push_str("\n还没有旧版本");
    }
    Ok(Output::Report(text, json!(v)))
}

fn changed(verb: &str, done: Changed) -> Output {
    let mut text = if done.changed { format!("{verb} {}", location(&done.file)) } else { "没有变化".to_owned() };
    if let Some(n) = done.saved_version {
        text.push_str(&format!("\n改动前的内容是第 {n} 版（恢复：satchel revert {} --to {n}）", done.file.id));
    }
    Output::Report(text, json!(done))
}

// ---- 参数转换 ----

fn with_input<R>(path: &Path, act: impl FnOnce(Input<'_>) -> Result<R>) -> Result<R> {
    if path == Path::new("-") { act(Input::Reader(&mut io::stdin().lock())) } else { act(Input::Path(path)) }
}

fn target(a: TargetArgs) -> Target {
    Target { file: a.file, project: a.project, expected: None }
}

fn edit_target(a: EditTargetArgs) -> Target {
    Target { expected: a.if_revision, ..target(a.target) }
}

fn scope(project: Option<ProjectName>, all: bool) -> Scope {
    match project {
        Some(project) => Scope::Project(project),
        None if all => Scope::All,
        None => Scope::Current,
    }
}

fn filter(a: FilterArgs) -> Result<Filter> {
    Ok(Filter {
        scope: scope(a.project, a.all),
        client: a.client,
        task: a.task,
        usage: a.usage,
        tags: a.tags,
        name: a.name,
        since: a.since.map(|s| parse_time(&s, false)).transpose()?,
        until: a.until.map(|s| parse_time(&s, true)).transpose()?,
    })
}

/// 按本地时区解释。`end` 表示作为终点：只写日期时算到当天结束。
fn parse_time(s: &str, end: bool) -> Result<Timestamp> {
    let local = match s.parse::<Date>() {
        // “2026-12-20T08:00”也能解析成日期，这里只接受纯日期。
        Ok(date) if s.len() == 10 => {
            let day = if end { date.tomorrow().ok() } else { Some(date) };
            day.map(DateTime::from)
        }
        _ => s.parse::<DateTime>().ok().map(|t| if end { t.saturating_add(1.nanosecond()) } else { t }),
    };
    local
        .and_then(|t| t.to_zoned(TimeZone::system()).ok())
        .map(|z| z.timestamp())
        .ok_or_else(|| Error::Invalid(format!("看不懂时间 {s:?}，请写成 2026-12-20 或 2026-12-20T08:00")))
}

// ---- 显示 ----

fn lines(items: impl Iterator<Item = String>, empty: &str) -> String {
    let text = items.collect::<Vec<_>>().join("\n");
    if text.is_empty() { empty.to_owned() } else { text }
}

fn time(t: Timestamp) -> String {
    t.to_zoned(TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string()
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

/// `客户/项目/任务/用途/文件名`，保证在一行内。
fn position(f: &FileInfo) -> String {
    let usage = f.usage.map(|u| format!("{u}/")).unwrap_or_default();
    printable(&format!("{}/{}/{}/{usage}{}", f.client, f.project, f.task, f.name))
}

fn location(f: &FileInfo) -> String {
    format!("{}  编号 {}", position(f), f.id)
}

fn file_line(f: &FileInfo) -> String {
    let tags = if f.tags.is_empty() { String::new() } else { format!("  [{}]", printable(&f.tags.join("，"))) };
    format!("{}  {}  {:>9}  {}{tags}  {}", f.id, time(f.changed_at), size(f.size), position(f), printable(&f.source))
}

fn project_text(p: &Project) -> String {
    let repos: Vec<String> = p.repos.iter().map(|r| r.dir.display().to_string()).collect();
    let text = if repos.is_empty() {
        format!("{}（没有代码目录）", p.name)
    } else {
        format!("{}  {}", p.name, repos.join("  "))
    };
    printable(&text)
}

fn broken_projects_text(broken: &[BrokenProject], hidden: usize) -> String {
    let line = |b: &BrokenProject| printable(&format!("提示：{} 的登记读不出来：{}", b.name, b.message));
    let mut text: String = broken.iter().map(|b| format!("\n{}", line(b))).collect();
    if hidden > 0 {
        text.push_str(&format!("\n提示：有 {hidden} 个登记读不出来，请用户在界面里查看"));
    }
    text
}

fn broken_projects_json(broken: &[BrokenProject]) -> Value {
    broken.iter().map(|b| json!({ "client": b.name.client, "name": b.name.name, "message": b.message })).collect()
}

fn unreadable_trash_text(broken: &[UnreadableTrash]) -> String {
    let line = |b: &UnreadableTrash| {
        format!(
            "\n提示：回收站条目 {} 读不出来（记录损坏，或目录被换成了符号链接），不能用命令恢复；没有改动它，在 {}",
            b.trash_id,
            b.directory.display()
        )
    };
    broken.iter().map(line).collect()
}

fn project_json(p: &Project) -> Value {
    json!({ "client": p.name.client, "name": p.name.name, "repos": p.repos, "registered_at": p.registered_at })
}

fn warning_text(w: &Warning) -> String {
    let path = if w.path.is_empty() { String::new() } else { format!("{} ", w.path) };
    printable(&format!("提示：{path}{}", w.message))
}

fn warnings_text(warnings: &[Warning]) -> String {
    warnings.iter().map(|w| format!("\n{}", warning_text(w))).collect()
}

fn warnings_json(warnings: &[Warning]) -> Value {
    warnings.iter().map(|w| json!({ "path": w.path, "message": w.message })).collect()
}

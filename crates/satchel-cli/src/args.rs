//! 命令行参数。文档注释就是 `--help` 的内容。

use clap::{Args, Parser, Subcommand};
use satchel_core::{ProjectName, Usage};
use std::path::PathBuf;

const OVERVIEW: &str = "\
文件按 客户/项目/任务/用途 存放。在已登记的代码目录或它的任何 git worktree 里运行，会自动认出当前项目。
用途有四种：输入资料、工作文档、交付物、日志临时；不写时按文件类型判断。
没有写任务的文件放在“未归类”。修改会自动留下旧版本，删除只进回收站。

每个客户有一个“公共”项目，存放跨项目资料。在该客户的任何项目里都能往里新增，但不能修改、移动、
删除或恢复里面的文件；要列出、搜索或读取，得同时打开“查看”和“跨项目访问”。其他客户的“公共”不能写。
“公共”不对应代码目录，第一次存入时自动建立。

指明文件时可以写：文件名、用途/文件名、任务/用途/文件名、绝对路径或文件编号。重名时会列出候选。

常用：
  satchel status                                       当前项目、权限和任务
  satchel add 口径说明.md --task 焦炭日报                存入一个文件
  echo '内容' | satchel add - --name 笔记.md            直接存入，不在代码目录留文件
  satchel add 接口约定.md --shared                      存到当前客户的“公共”，供它的各个项目共用
  satchel search 换秤                                   全文搜索
  satchel read 口径说明.md                              读取内容

退出码：0 成功；1 其他错误；2 参数错误；3 权限不允许；4 内容已变或同名文件已存在；
        5 找不到或指代不明；6 还没有配置、存放路径不可用或项目没有登记。
需要当场知道的事（文件被外部删除、记录损坏、读不了的目录等）以“提示：”开头写到标准错误，同一条只提示一次。
还没解决的可以随时用 satchel status 查看；解决后又发生的会重新提示。
加 --json 时，结果写到标准输出；错误和提示合成一个 JSON 对象写到标准错误：
  {\"error\":{\"code\",\"message\"},\"warnings\":[{\"path\",\"message\"}]}，没有的部分不出现。
文字输出里，文件名中的换行等控制字符显示成 \\n 这样的转义；要准确的文件名请用 --json 或编号。
以 - 开头的名称：选项写成 --name=-x.md；文件名放在 -- 之后，例如 satchel read -- -x.md。";

/// 统一存取开发过程中的工作资料：文档、SQL、截图、日志等，不放进代码仓库
#[derive(Parser)]
#[command(name = "satchel", version, after_long_help = OVERVIEW, disable_help_subcommand = true)]
pub struct Cli {
    /// 以 JSON 输出
    #[arg(long, global = true)]
    pub json: bool,
    /// 操作者名称，存入时记为文件来源，例如 Claude、Pi；不能用“我”和“外部”
    #[arg(long = "by", global = true, value_name = "名称", default_value = "agent")]
    pub by: String,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// 显示当前项目、权限开关、存放路径和当前项目的任务
    Status,
    /// 登记项目或查看登记情况；不受权限开关控制
    #[command(subcommand)]
    Project(ProjectCommand),
    /// 存入文件（“新增”权限）
    ///
    /// 默认复制，原文件不动。同名文件已存在时拒绝，不会覆盖。
    /// 加 --shared 存到当前客户的“公共”，不需要“跨项目访问”权限。存入之后不能再改，标签和用途要一次写好。
    Add(AddArgs),
    /// 列出文件，最近修改的在前（“查看”权限）
    #[command(visible_alias = "ls")]
    List(FilterArgs),
    /// 搜索文件名、标签和文本内容（“查看”权限）
    ///
    /// 不分大小写。写多个词时每个词都要出现；含空格的词请加引号。
    /// 超过 5 MB 的文本只能搜到开头 5 MB。
    Search(SearchArgs),
    /// 把内容写到标准输出（“查看”权限）
    ///
    /// 文本自动识别 UTF-8 和 GBK，统一输出 UTF-8。二进制文件和超过 5 MB 的文本要加 --raw，
    /// 或用 satchel path 取路径后自行打开。
    Read(ReadArgs),
    /// 输出文件的绝对路径，原样不转义（“查看”权限）
    Path(TargetArgs),
    /// 替换文件内容，原内容留作旧版本（“修改”权限）
    ///
    /// 日志和超过 50 MB 的文件不留旧版本。
    Write(WriteArgs),
    /// 改名，或移到别的任务、用途（“修改”权限）
    Mv(MvArgs),
    /// 增减标签（“修改”权限）
    Tag(TagArgs),
    /// 移入回收站（“删除”权限）
    Rm(RmArgs),
    /// 列出文件的旧版本（“查看”权限）
    ///
    /// 看旧版本的内容：satchel read <文件> --version <版本号>
    Versions(TargetArgs),
    /// 恢复到某个旧版本，当前内容也会留作旧版本（“修改”权限）
    Revert(RevertArgs),
    /// 列出回收站（“查看”权限）
    Trash(TrashArgs),
    /// 从回收站恢复到原位置（“删除”权限）
    Restore(RestoreArgs),
    /// 丢掉索引并重建；不影响文件、标签、旧版本和回收站（“查看”权限）
    ///
    /// 索引缺失或损坏时，任何命令都会自动重建，不需要这条命令。
    Reindex,
}

#[derive(Subcommand)]
pub enum ProjectCommand {
    /// 登记新项目；对应多个仓库时要一次写全
    ///
    /// 用同样的内容再登记一次不会改动什么。已经登记过的项目不能再加代码目录，“公共”也不能登记代码目录：
    /// 确实需要时，由用户在 Satchel 界面的“项目登记”里操作。没登记、但存放目录或回收站里已有资料的，
    /// 也只能由用户在界面里登记。
    Register(RegisterArgs),
    /// 列出所有已登记的项目
    List,
}

#[derive(Args)]
pub struct RegisterArgs {
    /// 客户名称，自己的项目可不写
    #[arg(long, value_name = "客户", default_value = satchel_core::DEFAULT_CLIENT)]
    pub client: String,
    /// 项目名称，默认用代码目录的名称
    #[arg(long, value_name = "项目")]
    pub name: Option<String>,
    /// 代码目录，可写多次，要在第一次登记时写全；默认是当前目录所在的仓库。worktree 会自动认出，不用登记
    #[arg(long, value_name = "目录")]
    pub repo: Vec<PathBuf>,
    /// 没有代码目录，例如存放跨项目资料的“公共”
    #[arg(long, conflicts_with = "repo", requires = "name")]
    pub no_repo: bool,
    /// 同时在代码仓库的 .git/hooks 里装上提交前检查，拦下新增的文档、日志、Office 和 PDF
    #[arg(long, conflicts_with = "no_repo")]
    pub pre_commit: bool,
}

#[derive(Args)]
pub struct AddArgs {
    /// 要存入的文件，可写多个；写 - 表示从标准输入读取
    #[arg(required = true, value_name = "文件")]
    pub files: Vec<PathBuf>,
    /// 任务名称，默认“未归类”；没有会自动新建
    #[arg(long, value_name = "任务")]
    pub task: Option<String>,
    /// 用途：输入资料、工作文档、交付物、日志临时
    #[arg(long = "use", value_name = "用途")]
    pub usage: Option<Usage>,
    /// 标签，可写多次或用逗号分隔
    #[arg(long = "tag", value_name = "标签", value_delimiter = ',')]
    pub tags: Vec<String>,
    /// 存入后的文件名，只能用于单个文件；从标准输入读取时必须写
    #[arg(long, value_name = "文件名")]
    pub name: Option<String>,
    /// 存好后删除原文件。原文件在 git 仓库里时拒绝，以免改动项目
    #[arg(long = "move")]
    pub remove_source: bool,
    /// 存到当前客户的“公共”，还没有时自动建立
    #[arg(long, conflicts_with = "project")]
    pub shared: bool,
    /// 项目，默认是当前项目。除了当前客户的“公共”，不能写入其他项目
    #[arg(long, value_name = "客户/项目")]
    pub project: Option<ProjectName>,
}

#[derive(Args)]
pub struct FilterArgs {
    /// 只看这个项目；看其他项目需要“跨项目访问”权限
    #[arg(long, value_name = "客户/项目", conflicts_with = "all")]
    pub project: Option<ProjectName>,
    /// 所有项目，需要“跨项目访问”权限
    #[arg(long)]
    pub all: bool,
    /// 只看这个客户，与 --all 一起用
    #[arg(long, value_name = "客户", requires = "all")]
    pub client: Option<String>,
    #[arg(long, value_name = "任务")]
    pub task: Option<String>,
    /// 用途：输入资料、工作文档、交付物、日志临时
    #[arg(long = "use", value_name = "用途")]
    pub usage: Option<Usage>,
    /// 标签，写多个时要同时带有
    #[arg(long = "tag", value_name = "标签", value_delimiter = ',')]
    pub tags: Vec<String>,
    /// 文件名包含这段文字
    #[arg(long, value_name = "文字")]
    pub name: Option<String>,
    /// 修改时间不早于，例如 2026-12-20 或 2026-12-20T08:00
    #[arg(long, value_name = "时间")]
    pub since: Option<String>,
    /// 修改时间不晚于；只写日期时包含当天
    #[arg(long, value_name = "时间")]
    pub until: Option<String>,
}

#[derive(Args)]
pub struct SearchArgs {
    #[arg(required = true, value_name = "词")]
    pub terms: Vec<String>,
    /// 最多显示多少个文件
    #[arg(long, value_name = "数量", default_value_t = 50)]
    pub limit: usize,
    #[command(flatten)]
    pub filter: FilterArgs,
}

#[derive(Args)]
pub struct TargetArgs {
    /// 文件名、用途/文件名、任务/用途/文件名、绝对路径或文件编号
    #[arg(value_name = "文件")]
    pub file: String,
    /// 文件所在的项目，默认是当前项目
    #[arg(long, value_name = "客户/项目")]
    pub project: Option<ProjectName>,
}

#[derive(Args)]
pub struct EditTargetArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// 只在内容仍是这个版本时才执行；取值是 --json 输出里的 revision
    #[arg(long, value_name = "revision")]
    pub if_revision: Option<String>,
}

#[derive(Args)]
pub struct ReadArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// 读取第几个旧版本
    #[arg(long, value_name = "版本号")]
    pub version: Option<u32>,
    /// 原样输出字节，不识别编码，也不限大小
    #[arg(long, conflicts_with_all = ["json", "encoding"])]
    pub raw: bool,
    /// 自动识别不对时指定编码，例如 gbk、utf-8
    #[arg(long, value_name = "编码")]
    pub encoding: Option<String>,
}

#[derive(Args)]
pub struct WriteArgs {
    #[command(flatten)]
    pub edit: EditTargetArgs,
    /// 新内容所在的文件；默认从标准输入读取
    #[arg(long, value_name = "文件", default_value = "-")]
    pub from: PathBuf,
}

#[derive(Args)]
#[command(group = clap::ArgGroup::new("to").required(true).multiple(true).args(["name", "task", "usage"]))]
pub struct MvArgs {
    #[command(flatten)]
    pub edit: EditTargetArgs,
    /// 新文件名
    #[arg(long, value_name = "文件名")]
    pub name: Option<String>,
    /// 移到这个任务；没有会自动新建
    #[arg(long, value_name = "任务")]
    pub task: Option<String>,
    /// 移到这个用途
    #[arg(long = "use", value_name = "用途")]
    pub usage: Option<Usage>,
}

#[derive(Args)]
#[command(group = clap::ArgGroup::new("change").required(true).multiple(true).args(["add", "remove"]))]
pub struct TagArgs {
    #[command(flatten)]
    pub edit: EditTargetArgs,
    /// 加上标签，可写多次或用逗号分隔
    #[arg(long, value_name = "标签", value_delimiter = ',')]
    pub add: Vec<String>,
    /// 去掉标签
    #[arg(long, value_name = "标签", value_delimiter = ',')]
    pub remove: Vec<String>,
}

#[derive(Args)]
pub struct RmArgs {
    /// 要删除的文件，可写多个
    #[arg(required = true, value_name = "文件")]
    pub files: Vec<String>,
    #[arg(long, value_name = "客户/项目")]
    pub project: Option<ProjectName>,
}

#[derive(Args)]
pub struct RevertArgs {
    #[command(flatten)]
    pub edit: EditTargetArgs,
    /// 恢复到第几版，见 satchel versions
    #[arg(long, value_name = "版本号")]
    pub to: u32,
}

#[derive(Args)]
pub struct TrashArgs {
    /// 只看这个项目；看其他项目需要“跨项目访问”权限
    #[arg(long, value_name = "客户/项目", conflicts_with = "all")]
    pub project: Option<ProjectName>,
    /// 所有项目，需要“跨项目访问”权限
    #[arg(long)]
    pub all: bool,
}

#[derive(Args)]
pub struct RestoreArgs {
    /// 回收站编号，见 satchel trash
    #[arg(value_name = "回收站编号")]
    pub trash_id: String,
    /// 换个文件名恢复，用于原位置已有同名文件时
    #[arg(long, value_name = "文件名")]
    pub name: Option<String>,
}

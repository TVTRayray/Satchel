# Satchel

本机工作资料管理软件：按客户、项目、任务统一存放开发过程中的文档和产物，不进代码仓库。Rust + GPUI，面向 Linux / KDE Wayland。

包括核心库、供 agent 使用的 `satchel` 命令行和供人使用的桌面界面。

## 结构

- `crates/satchel-core`：存放、索引、旧版本、回收站和权限。不依赖界面。
- `crates/satchel-cli`：命令行，供 agent 使用，受权限开关约束。
- `crates/satchel-app`：桌面界面 `satchel-app`，供人使用，不受权限开关约束。只调用核心库，文件操作和规则都在核心库里。

存放路径里的文件和 JSON 是唯一依据，目录结构见 `crates/satchel-core/src/layout.rs` 开头。
SQLite 索引在 `$XDG_DATA_HOME/satchel/index/`，可以随时删除，下次运行自动重建。

## 使用

安装：`packaging/install.sh`。它编译 release 版，装好 `~/.local/bin` 里的两个命令、应用菜单入口、图标，以及给 agent 的 skill（`~/.agents/skills/satchel`，Claude 用软链接）；重跑就是升级，`--uninstall` 卸载。
不需要 root，不碰配置和存放目录；有不是它装的同名文件时不覆盖。

第一次打开界面时选一个不在任何 git 仓库里的空目录，用来存放资料。权限和存放路径之后都在界面的“设置”里改，
它们写在 `~/.config/satchel/config.toml`：

```toml
root = "~/satchel"

[permissions]        # 只约束命令行；省略时为下面的默认值
add = true
view = true
edit = true
delete = true
cross_project = false
```

`packaging/skills/satchel` 是这个 skill 的原文，说明什么该存、怎么存；改它之后重跑安装脚本。

在代码目录里登记一次，之后在它的任何 worktree 里都能用：

```sh
satchel project register --client 某客户 --name 某项目
satchel add 口径说明.md --task 日报
satchel add 接口约定.md --shared   # 存到该客户各项目共用的“公共”
satchel search 口径
satchel --help
```

命令行只能登记新项目，一个项目对应多个仓库时要一次写全（`--repo` 可写多次）；同样的内容再登记一次不会改动什么。
已有的项目不能再加代码目录，“公共”也不能登记代码目录，否则随便一个目录都能变成别的项目。这只能减少误用，不是安全边界。
确实要改时，由用户在界面的“项目登记”里操作。

## 界面

运行 `satchel-app`。命令行存入的文件、外部软件的改动会自动出现，不用重启。

| 键 | 作用 |
|---|---|
| Ctrl+K | 搜索文件名和正文 |
| Ctrl+F，F3 / Shift+F3 | 在文件里查找，下一处 / 上一处 |
| Ctrl+O | 用外部软件打开 |
| F5 | 立即重新扫描 |
| Tab、方向键、回车 | 切换区域、移动、打开 |
| Esc | 逐层退出查找、搜索和窄窗口里的文件页 |

用外部软件打开时，`.sql` 默认用 Kate，其余用桌面默认软件。可以按扩展名或类型指定，写在同一个配置文件里，文件路径会加在最后：

```toml
[open_with]          # 类型：md sql code json html log csv image other
sql = "kate"
csv = "libreoffice --calc"
py = "code"
```

等宽字体优先用 Noto Sans Mono CJK SC，界面字体优先用 Noto Sans CJK SC；没装时用系统里其他字体，中文可能没有粗体。

设环境变量 `SATCHEL_TRACE=1` 会在标准错误里输出启动、扫描和打开文件的耗时。

## 检查

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
desktop-file-validate packaging/satchel.desktop
```

# Satchel

本机工作资料管理软件：按客户、项目、任务统一存放开发过程中的文档和产物，不进代码仓库。Rust + GPUI，面向 Linux / KDE Wayland。

目前有核心库和 `satchel` 命令行，桌面界面尚未开始。

## 结构

- `crates/satchel-core`：存放、索引、旧版本、回收站和权限。不依赖界面。
- `crates/satchel-cli`：命令行，供 agent 使用，受权限开关约束。

存放路径里的文件和 JSON 是唯一依据，目录结构见 `crates/satchel-core/src/layout.rs` 开头。
SQLite 索引在 `$XDG_DATA_HOME/satchel/index/`，可以随时删除，下次运行自动重建。

## 使用

编译：`cargo build --release`，得到 `target/release/satchel`。

先建一个不在任何 git 仓库里的空目录，再新建 `~/.config/satchel/config.toml`：

```toml
root = "~/satchel"

[permissions]        # 只约束命令行；省略时为下面的默认值
add = true
view = true
edit = true
delete = true
cross_project = false
```

在代码目录里登记一次，之后在它的任何 worktree 里都能用：

```sh
satchel project register --client 某客户 --name 某项目
satchel add 口径说明.md --task 日报
satchel add 接口约定.md --shared   # 存到该客户各项目共用的“公共”
satchel search 口径
satchel --help
```

## 检查

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

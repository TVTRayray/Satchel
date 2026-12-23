---
name: satchel
description: 用 satchel 命令存放和查找工作资料，不把它们留在代码仓库里。要新建或保存需求、设计、分析、报告、交接说明等文档，或者给人执行的 SQL、导出数据、截图、日志、Office/PDF 时使用；要查找、读取、修改以前存过的这类资料时也使用。Use whenever a task produces or needs work documents, reports, notes, ad-hoc SQL, exports, screenshots or logs. 不用于代码、README、CHANGELOG、AGENTS.md/CLAUDE.md/GEMINI.md、随代码执行的迁移 SQL、.spec-workflow/ 和仓库里已有的文件。
---

# Satchel：工作资料存放

工作资料按 客户/项目/任务/用途 存在本机统一的目录里，不进代码仓库。在代码目录或它的任何 worktree 里运行命令，会自动认出当前项目。

## 什么存进来，什么留在仓库

- **存进来：** 你新写的设计、分析、报告、交接说明；给人执行的 SQL、报表、交付文档；用户给的需求表、截图、导出数据；和问题有关的日志、临时文件。
- **留在仓库：** 代码、README、CHANGELOG、LICENSE、`AGENTS.md`/`CLAUDE.md`/`GEMINI.md`、程序资源、随代码执行的迁移 SQL、`.spec-workflow/`，以及仓库里已有的文件（直接在原处改，不要搬走）。
- 用户明确要求放在别处时，按用户说的做。

## 存入

直接从标准输入存，不要先在仓库里生成文件：

```sh
satchel status                       # 先看当前项目、权限和已有任务
satchel --by Claude add - --name 口径说明.md --task 焦炭日报 --tag 需求 <<'EOF'
# 口径说明
……
EOF
```

- `--by` 写你自己的名称（Claude、Pi、Antigravity）。
- `--task` 优先用 `status` 列出的已有任务；没有合适的就起一个简短的名称，会自动新建。
- 用途按文件类型判断，不对时用 `--use` 指定：输入资料、工作文档、交付物、日志临时。给人执行的 SQL 用 `--use 交付物`。
- 必须先生成文件的（图片、Office、PDF、程序输出）在系统临时目录里生成，再 `satchel add <文件> --task … --move`。
- 供同一客户多个项目共用的加 `--shared`，存进去之后你就不能再改。

存好后把命令输出的位置告诉用户。

## 查找、读取和修改

```sh
satchel list                         # 当前项目的文件，最近修改的在前
satchel search 换秤                   # 搜文件名、标签和正文
satchel read 口径说明.md
satchel write 口径说明.md <<'EOF'     # 替换全部内容，原内容自动留作旧版本
……
EOF
```

- 先查再写：已有同一份文档时用 `write` 更新，不要另存一份“v2”。
- 只改一小处时，用 `satchel path <文件>` 取得路径，再用你的编辑工具直接改。必须是开着“修改”权限时才能这样做。
- 重名时会列出候选，按提示写成 `任务/用途/文件名` 或用编号。
- 改名、移动、标签、删除、恢复见 `satchel --help`。除非用户要求，不要删除。

## 出错时

| 退出码 | 怎么办 |
|---|---|
| 3 权限不允许 | 把原话告诉用户，由用户在 Satchel 界面里决定。不要改配置文件，也不要绕过命令直接读写存放目录 |
| 4 同名或内容已变 | 先 `read` 看现有内容，再决定更新还是换名称 |
| 6 项目没有登记 | 问用户属于哪个客户、叫什么项目，再运行 `satchel project register --client <客户> --name <项目>`；加 `--pre-commit` 会在本地装上提交前检查，先问用户要不要 |
| 6 还没有配置 | 请用户打开 Satchel 界面，选一个存放目录 |
| 6 存放目录不可用 | 把原话告诉用户，由用户处理，例如挂载磁盘。不要自己新建目录或改配置文件 |

不能存进 Satchel 时，把内容直接写在回答里，或者问用户放哪里，不要留在仓库里。

提交时被“提交前检查”拦下：先 `satchel add <文件> --task …`，确认存好后用 `git rm -f -- <文件>` 把仓库里这个刚新增的原件一起去掉，不要留下未跟踪的文件。只对你这次新写的文件这样做，不是你写的先问用户。不要用 `--no-verify` 跳过，除非用户同意。

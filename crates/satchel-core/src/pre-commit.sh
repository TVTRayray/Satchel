#!/bin/sh
# satchel-pre-commit 3
# 由 Satchel 安装，只在本机有效。要去掉，请在 Satchel 界面的“项目登记”里操作。
#
# 只看这次新增的文件：文档、日志、Office、PDF 拦下，SQL 和图片只提醒。
# README、CHANGELOG、LICENSE、AGENTS.md、CLAUDE.md、GEMINI.md 和 .spec-workflow/ 不管。

here=$(cd "$(dirname "$0")" && pwd)
# 别的工具接管后可能又回头来调用我们，只查一次。
[ "$SATCHEL_PRE_COMMIT" = "$here" ] && exit 0
export SATCHEL_PRE_COMMIT="$here"

list=$(
    git diff --cached --no-ext-diff --name-only --diff-filter=A -M -z | tr '\n\0' '?\n' | LC_ALL=C awk '
    {
        path = tolower($0)
        if (path ~ /(^|\/)\.spec-workflow\//) next
        name = path
        sub(/.*\//, "", name)
        office = name ~ /\.(rtf|pdf|doc|docx|docm|dotx|dotm|xls|xlsx|xlsm|xlsb|xlt|xltx|xltm|ppt|pptx|pptm|pps|ppsx|potx|vsd|vsdx|odt|ods|odp|wps|et|dps)$/
        # README 和 CHANGELOG 后面可以带语言，例如 readme.zh-cn.md；带别的词的是普通文档。
        if (!office && (name ~ /^(readme|changelog)([._-][a-z][a-z][a-z]?([_-][a-z0-9]+)?)?(\.(md|markdown|rst|adoc|txt))?$/ ||
            name ~ /^licen[sc]e([._-][a-z0-9.+-]+)?$/ || name ~ /^(agents|claude|gemini)\.md$/)) next
        if (office || name ~ /\.(md|markdown|rst|adoc|drawio)$/ ||
            name ~ /\.log(\.([0-9-]+|gz|xz|zst|bz2))*$/) print "B" $0
        else if (name ~ /\.(sql|png|jpg|jpeg|webp|gif|bmp)$/) print "W" $0
    }'
)

blocked= noticed=
merging=$(git rev-parse -q --verify MERGE_HEAD 2>/dev/null || git rev-parse -q --verify CHERRY_PICK_HEAD 2>/dev/null)
while IFS= read -r line; do
    [ -n "$line" ] || continue
    path=${line#?}
    # 合并或拣选时，对方提交里早就有的不算新增。
    if [ -n "$merging" ] && git cat-file -e "$merging:$path" 2>/dev/null; then continue; fi
    case $line in
    B*) blocked="$blocked  $path
" ;;
    W*) noticed="$noticed  $path
" ;;
    esac
done <<END
$list
END

if [ -n "$noticed" ]; then
    printf '%s\n%s' "Satchel 提醒：这次新增了 SQL 或图片。如果是工作资料，请改存到 Satchel：" "$noticed" >&2
fi
if [ -n "$blocked" ]; then
    printf '%s\n%s%s\n' "Satchel：没有提交。这次新增了文档、日志或 Office/PDF 文件：" "$blocked" \
        "工作资料请存到 Satchel；存好之后，把仓库里这个刚新增的原件一起去掉：
  satchel add <文件> --task <任务> && git rm -f -- <文件>
确实属于仓库的，由用户本人决定用 git commit --no-verify 提交，agent 不要自己跳过。" >&2
    exit 1
fi

next=$here/pre-commit.before-satchel
[ -x "$next" ] || exit 0
# 它可能靠自己的文件名判断该做什么，所以是 shell 脚本的，用原来的 $0 在同一个解释器里运行。
IFS= read -r first <"$next"
set -f
case $first in '#!'*) set -- ${first#??} ;; *) set -- ;; esac
set +f
case $1 in */env) shift ;; esac
[ "$1" = -S ] && shift
case ${1##*/} in
sh | bash | dash | ksh) exec "$@" -c '. "${0%/*}/pre-commit.before-satchel"' "${0%/*}/pre-commit" ;;
esac
exec "$next"

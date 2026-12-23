#!/bin/sh
# satchel-pre-commit 1
# 由 Satchel 安装，只在本机有效。要去掉，请在 Satchel 界面的“项目登记”里操作。
#
# 只看这次新增的文件：文档、日志、Office、PDF 拦下，SQL 和图片只提醒。
# README、LICENSE、AGENTS.md、CLAUDE.md 和 .spec-workflow/ 不管。

list=$(
    git diff --cached --no-ext-diff --name-only --diff-filter=A -M -z | tr '\n\0' '?\n' | LC_ALL=C awk '
    {
        path = tolower($0)
        if (path ~ /(^|\/)\.spec-workflow\//) next
        name = path
        sub(/.*\//, "", name)
        if (name ~ /^(readme|license|licence)([._-].*)?$/ || name == "agents.md" || name == "claude.md") next
        if (name ~ /\.(md|markdown|rst|adoc|rtf|pdf|doc|docx|docm|dot|dotx|xls|xlsx|xlsm|xlsb|ppt|pptx|pptm|odt|ods|odp|wps|et|dps)$/ ||
            name ~ /\.log(\.([0-9-]+|gz|xz|zst|bz2))*$/) print "B" $0
        else if (name ~ /\.(sql|png|jpg|jpeg|webp|gif|bmp)$/) print "W" $0
    }'
)

blocked= noticed=
merging=$(git rev-parse -q --verify MERGE_HEAD 2>/dev/null)
while IFS= read -r line; do
    [ -n "$line" ] || continue
    path=${line#?}
    # 合并时，对方分支里早就有的不算新增。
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
        "工作资料请存到 Satchel，再从这次提交里去掉：
  satchel add <文件> --task <任务>
  git rm --cached -- <文件>
确实属于仓库的，由用户本人决定用 git commit --no-verify 提交，agent 不要自己跳过。" >&2
    exit 1
fi

next=$(dirname "$0")/pre-commit.before-satchel
if [ -x "$next" ]; then exec "$next" "$@"; fi
exit 0

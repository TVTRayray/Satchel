#!/usr/bin/env bash
# 编译并安装 Satchel，只装到当前用户的目录，不需要 root，不设开机自启。
#
#   packaging/install.sh                 安装；重跑就是升级
#   packaging/install.sh --uninstall     卸载
#   packaging/install.sh --built <目录>  不编译，用这个目录里现成的 satchel 和 satchel-app
#
# 装五个文件：~/.local/bin 里的两个命令、应用菜单入口、图标，和 ~/.agents/skills 里给 agent 的 skill；
# 用 Claude Code 的（有 ~/.claude），再给它建一个指向 skill 的软链接。装过什么记在
# ~/.local/share/satchel/installed.sha256；同名文件不是它装的，或者装好后被改过，就不覆盖也不删除。
# 不碰配置、存放目录和索引。
set -euo pipefail

die() { echo "错误：$*" >&2; exit 1; }
usage() { sed -n '2,11p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"
uninstall=0 built=""
while (($#)); do
  case "$1" in
    --uninstall) uninstall=1 ;;
    --built) built="$(realpath -e -- "${2:?--built 后面要写目录}")"; shift ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
  esac
  shift
done
((EUID != 0)) || die "不要用 root 运行，它只装到当前用户的目录"
[[ "${HOME:-}" == /* ]] || die "没有设置 HOME"
data="${XDG_DATA_HOME:-}"
[[ "$data" == /* ]] || data="$HOME/.local/share"
bin="$HOME/.local/bin"
# 菜单入口和安装记录都按行读，路径里有这些字符会被读错
[[ "$bin$data" != *[$'\n\\"`$%']* ]] || die "主目录的路径里有不支持的字符：$bin"

icons="$data/icons/hicolor"
record="$data/satchel/installed.sha256"
targets=("$bin/satchel" "$bin/satchel-app" "$data/applications/satchel.desktop" "$icons/scalable/apps/satchel.svg"
  "$HOME/.agents/skills/satchel/SKILL.md")
skill="$HOME/.agents/skills/satchel" link="$HOME/.claude/skills/satchel"

hash_of() { sha256sum <"$1" | cut -d' ' -f1; }
exists() { [[ -e "$1" || -L "$1" ]]; }
# 是它装的，而且之后没被改过
ours() { [[ -f "$1" && ! -L "$1" && -f "$record" ]] && grep -qxF -- "$(hash_of "$1")  $1" "$record"; }
our_link() { [[ -L "$link" && "$(realpath -m -- "$link")" == "$(realpath -m -- "$skill")" ]]; }
# 两个 skills 目录本来就是同一个，不用再建链接
same_place() { [[ "$(realpath -m -- "$(dirname "$link")")" == "$(realpath -m -- "$(dirname "$skill")")" ]]; }
# 有一个不能换，就什么都不装
check_targets() {
  local t bad=""
  for t in "${targets[@]}"; do ! exists "$t" || ours "$t" || bad="$t"; done
  same_place || ! exists "$link" || our_link || bad="$link"
  [[ -z "$bad" ]] || die "$bad 已经存在，不是它装的，或者装好后被改过。没有安装任何东西；请先看看它是什么，移走后再运行"
}

if ((uninstall)); then
  kept=0
  for t in "${targets[@]}"; do
    exists "$t" || continue
    if ours "$t"; then rm -- "$t"; echo "已删除 $t"; else kept=1; echo "没有删除 $t：不是它装的，或者装好后被改过" >&2; fi
  done
  if same_place; then :; elif our_link; then rm -- "$link"; echo "已删除 $link"; elif exists "$link"; then kept=1; echo "没有删除 $link：不是它装的" >&2; fi
  rmdir -- "$skill" 2>/dev/null || true
  [[ ! -d "$icons" ]] || touch -c -- "$icons"
  ((kept == 0)) || exit 1
  rm -f -- "$record"
  echo "已卸载。配置、存放目录和索引都没有动。"
  exit 0
fi

stage=""
trap '[[ -z "$stage" ]] || rm -rf -- "$stage"; rm -f -- "${targets[@]/%/.satchel-new}"' EXIT

if [[ -z "$built" ]]; then
  # 先看能不能装，免得编译完才发现
  check_targets
  # 写明输出目录，免得设过别的位置时装上这里的旧程序
  (cd "$root" && cargo build --release --locked --target-dir "$root/target" -p satchel-cli -p satchel-app)
  built="$root/target/release"
fi
for f in satchel satchel-app; do [[ -f "$built/$f" && -x "$built/$f" ]] || die "找不到 $built/$f"; done

stage="$(mktemp -d)"
sources=("$stage/satchel" "$stage/satchel-app" "$stage/satchel.desktop" "$stage/satchel.svg" "$stage/SKILL.md")
cp -- "$built/satchel" "$built/satchel-app" "$here/satchel.svg" "$here/skills/satchel/SKILL.md" "$stage"
while IFS= read -r line; do
  case "$line" in '#'*) ;; Exec=*) printf 'Exec="%s"\n' "$bin/satchel-app" ;; *) printf '%s\n' "$line" ;; esac
done <"$here/satchel.desktop" >"$stage/satchel.desktop"

check_targets
lines=""
for i in "${!targets[@]}"; do lines+="$(hash_of "${sources[i]}")  ${targets[i]}"$'\n'; done
mkdir -p -- "$(dirname "$record")"
# 新旧两份都先记下：中途断了，已经换掉的和没换的都还认得，重跑就能接着装
printf '%s' "$lines" >>"$record"
for i in "${!targets[@]}"; do
  t="${targets[i]}" mode=644
  ((i > 1)) || mode=755
  mkdir -p -- "$(dirname "$t")"
  # 换名而不是改写，正在运行的程序不受影响
  install -m "$mode" -- "${sources[i]}" "$t.satchel-new"
  mv -fT -- "$t.satchel-new" "$t"
  echo "已安装 $t"
done
if [[ -d "$HOME/.claude" ]] && ! same_place && ! our_link; then
  mkdir -p -- "$(dirname "$link")"
  ln -s -- "$skill" "$link"
  echo "已安装 $link"
fi
printf '%s' "$lines" >"$record.new"
mv -fT -- "$record.new" "$record"
# 桌面按这个目录的时间判断图标有没有变
touch -c -- "$icons"

echo "版本：$("$bin/satchel" --version)"
[[ ":$PATH:" == *":$bin:"* ]] || echo "注意：$bin 不在 PATH 里，要加进去才能直接运行 satchel"
! pgrep -xu "$EUID" satchel-app >/dev/null || echo "正在运行的 Satchel 还是旧版，关掉重开后生效"

#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# PON/ONU 插件一键管理：安装 / 卸载 / 状态 / 下载，一个脚本搞定。
# 国内可直连或走加速镜像；下载后按 GitHub 公布的 size + sha256 校验。
#
# 【交互菜单】直接运行即可（推荐）：
#   wget -qO- https://raw.githubusercontent.com/likz0421/openwrt-pon-onu-backup/main/install.sh | sh
#   sh install.sh
#
# 【命令行模式】便于脚本/一键调用：
#   sh install.sh --install [--yes]          安装或更新到最新 Release
#   sh install.sh --uninstall [--purge]      卸载（--purge 同时清配置/备份）
#   sh install.sh --status                   查看架构/包管理器/已装状态
#   sh install.sh --download                 只下载安装包到本地，不安装
#   sh install.sh --local a.apk [b.apk]      离线安装本地包
#   sh install.sh --help                     显示帮助
#
# 通用参数：
#   --repo owner/repo     指定仓库（默认 likz0421/openwrt-pon-onu-backup）
#   --tag v1.0.6          指定版本（默认最新）
#   --arch aarch64_cortex-a53  手动指定架构（自动检测失败时用）
#   --mirror <前缀>       自定义加速前缀
#   --no-mirror           只用 GitHub 直连
#   --dry-run             只下载/解析，不真正安装或卸载
#   --yes / -y            跳过确认
#
# 环境变量：PON_ONU_REPO / PON_ONU_TAG / PON_ONU_ARCH / PON_ONU_MIRROR
#           PON_ONU_NO_MIRROR / PON_ONU_YES / PKG_MANAGER=apk|opkg

PKG_CLI=pon-onu-backup
PKG_LUCI=luci-app-pon-onu-backup
DEFAULT_REPO="likz0421/openwrt-pon-onu-backup"
WORKDIR=/tmp/pon-onu-backup-install
DOWNLOAD_DIR=/tmp/pon-onu-backup-downloads
BACKUP_DIR=/tmp/pon-onu-backup
CONFIG_FILE=/etc/config/pon-onu-backup
IDENTITY_HELPER=/usr/libexec/pon-onu-backup-identity
DEBUG_BUNDLE=/tmp/pon-debug.tar.gz

REPO="${PON_ONU_REPO:-$DEFAULT_REPO}"
TAG="${PON_ONU_TAG:-}"
ARCH="${PON_ONU_ARCH:-}"
MIRROR="${PON_ONU_MIRROR:-}"
NO_MIRROR="${PON_ONU_NO_MIRROR:-0}"
ASSUME_YES="${PON_ONU_YES:-0}"
DRY_RUN=0
PURGE=0
MODE=""
LOCAL_PKGS=""

# 镜像按实测速度排序：gh-proxy.com / ghfast.top 最快且完整；
# ghproxy.net 明显慢（曾出现截断），放后面兜底。
# 注意：这里是“域名前缀”，下载时直接拼完整 URL（$m$url），
# 所以只写到 https://域名/ 即可，不要带 /https://github.com/，否则会双重拼接。
GITHUB_MIRRORS="
https://gh-proxy.com/
https://ghfast.top/
https://github.moeyy.xyz/
https://ghproxy.net/
"
# API 镜像同样是“域名前缀”，拼完整 $api（https://api.github.com/...）。
API_MIRRORS="
https://gh-proxy.com/
https://ghfast.top/
https://ghproxy.net/
"

log()  { echo "[$1] $2"; }
info() { echo "  $*"; }
warn() { echo "[警告] $*" >&2; }
die()  { echo "[错误] $*" >&2; exit 1; }

# 交互输入：wget|sh 时 stdin 是脚本管道，必须从 /dev/tty 读；无 tty 才退回 stdin。
# tty 是否真的可打开（-r 在无控制终端的环境会误报，必须实际打开一次）。
# 用子 shell 的 exec 探测：失败只影响子 shell；若用 ":" 这类 special builtin，
# 重定向失败会让 ash 直接退出整个脚本。
tty_ready() { ( exec 3</dev/tty ) 2>/dev/null; }

read_input() {
	# wget|sh 时 stdin 是脚本管道，必须从 /dev/tty 读；tty 不可用则回退 stdin。
	if tty_ready && read -r "$@" < /dev/tty; then
		return 0
	fi
	read -r "$@"
}
pause() {
	tty_ready || return 0
	printf '按回车返回菜单...'
	read -r _dummy < /dev/tty || true
}

show_help() {
	sed -n '3,26p' "$0" 2>/dev/null | sed 's/^# \{0,1\}//' || cat <<'EOF'
交互菜单：直接运行 sh install.sh
命令行：--install / --uninstall / --status / --download / --local / --help
通用：--repo / --tag / --arch / --mirror / --no-mirror / --dry-run / --yes
EOF
}

while [ $# -gt 0 ]; do
	case "$1" in
		--install)    MODE=install; shift ;;
		--uninstall)  MODE=uninstall; shift ;;
		--status)     MODE=status; shift ;;
		--download)   MODE=download; shift ;;
		--repo)       REPO="$2"; shift 2 ;;
		--tag)        TAG="$2"; shift 2 ;;
		--arch)       ARCH="$2"; shift 2 ;;
		--mirror)     MIRROR="$2"; shift 2 ;;
		--no-mirror)  NO_MIRROR=1; shift ;;
		--purge)      PURGE=1; shift ;;
		--yes|-y)     ASSUME_YES=1; shift ;;
		--dry-run)    DRY_RUN=1; shift ;;
		--local)
			shift
			MODE=install
			while [ $# -gt 0 ] && [ "${1#-}" = "$1" ]; do
				LOCAL_PKGS="$LOCAL_PKGS $1"; shift
			done
			;;
		-h|--help)    show_help; exit 0 ;;
		*) die "未知参数: $1（--help 查看用法）" ;;
	esac
done

[ -n "$MODE" ] || MODE=menu

# ---------------------------------------------------------------- 包管理器
PKG_MANAGER="${PKG_MANAGER:-}"
if [ -n "$PKG_MANAGER" ]; then
	case "$PKG_MANAGER" in apk|opkg) ;; *) die "PKG_MANAGER 只能是 apk 或 opkg" ;; esac
elif command -v apk >/dev/null 2>&1; then
	PKG_MANAGER=apk
elif command -v opkg >/dev/null 2>&1; then
	PKG_MANAGER=opkg
else
	# 非 OpenWrt（如本地验证）：默认按 ipk 处理，实际安装会给出明确提示
	PKG_MANAGER=opkg
fi
if [ "$PKG_MANAGER" = "apk" ]; then PKG_EXT=apk; else PKG_EXT=ipk; fi

command -v wget >/dev/null 2>&1 || die "缺少 wget，请先安装：apk add wget 或 opkg install wget"

# apk-tools 3.x 提供全局 --no-network：安装本地包时禁止联网刷新仓库索引。
# 不加的话，apk 在 add/del 后重建 world 时会去拉 immortalwrt 的 packages.adb，
# 在断网/慢网设备上报一堆 "wget: exited with error 8 / unexpected end of file"，
# 既吵又慢——而本地包安装根本不需要碰远程源。
# 旧版 apk（v2）无此选项，运行时探测后降级。
APK_NO_NET=""
if [ "$PKG_MANAGER" = "apk" ] && apk --help 2>&1 | grep -q -- '--no-network'; then
	APK_NO_NET="--no-network"
fi

pkg_install_cmd() {
	if [ "$PKG_MANAGER" = "apk" ]; then
		# shellcheck disable=SC2086
		apk $APK_NO_NET add --allow-untrusted "$1"
	else
		opkg install --force-reinstall "$1"
	fi
}
pkg_remove() {
	if [ "$PKG_MANAGER" = "apk" ]; then
		# shellcheck disable=SC2086
		apk $APK_NO_NET del "$1"
	else
		opkg remove "$1"
	fi
}
pkg_list_installed() {
	if [ "$PKG_MANAGER" = "apk" ]; then
		apk info -e "$1" >/dev/null 2>&1
	else
		opkg list-installed 2>/dev/null | grep -q "^$1 "
	fi
}
pkg_update() {
	if [ "$PKG_MANAGER" = "apk" ]; then
		apk update >/dev/null 2>&1
	else
		opkg update >/dev/null 2>&1
	fi
}

# ---------------------------------------------------------------- 环境检测
detect_arch() {
	[ -n "$ARCH" ] && { echo "$ARCH"; return 0; }
	if [ -f /etc/openwrt_release ]; then
		local da
		# 必须先用 grep 锚定 ^DISTRIB_ARCH= 行再清理引号。
		# 不能用 sed -n 's/.../p'：p 标志会在每条替换后打印，
		# 例如 s/['"]$//p 会把 DISTRIB_ID='PonWrt' 这种非目标行也打印出来。
		da=$(grep -m1 '^DISTRIB_ARCH=' /etc/openwrt_release 2>/dev/null \
			| sed "s/^DISTRIB_ARCH=//; s/^['\"]//; s/['\"]$//")
		[ -n "$da" ] && { echo "$da"; return 0; }
	fi
	local model cpu
	model=$(cat /proc/cpuinfo 2>/dev/null | grep -m1 -E '^(model name|Hardware|Processor|cpu model)' | sed 's/.*: *//')
	cpu=$(uname -m 2>/dev/null)
	case "$cpu" in
		aarch64|arm64)
			case "$model" in
				*Cortex-A53*|*cortex-a53*) echo aarch64_cortex-a53 ;;
				*Cortex-A72*|*cortex-a72*) echo aarch64_cortex-a72 ;;
				*) echo aarch64_generic ;;
			esac ;;
		x86_64|amd64) echo x86_64 ;;
		mipsel|mips)  echo mipsel_24kc ;;
		armv7l|armhf) echo arm_cortex-a7_neon-vfpv4 ;;
		*) return 1 ;;
	esac
}
detect_version() {
	[ -f /etc/openwrt_release ] || { echo "unknown"; return 0; }
	local dv
	# 同 detect_arch：先 grep 锚定目标行，避免 sed 的 p 标志误打印其它行
	dv=$(grep -m1 '^DISTRIB_RELEASE=' /etc/openwrt_release 2>/dev/null \
		| sed "s/^DISTRIB_RELEASE=//; s/^['\"]//; s/['\"]$//")
	[ -n "$dv" ] && echo "$dv" || echo "unknown"
}

# ---------------------------------------------------------------- 下载/解析
# 启动时探测 wget 能力：GNU wget 支持 --no-hsts / -t（限制重试）；
# OpenWrt 常见的 uclient-fetch 不支持这两个参数，保持兼容不传。
WGET_EXTRA=""
if wget --help 2>&1 | grep -q -- '--no-hsts'; then
	# --no-hsts：去掉 HSTS 警告噪音；-t 2：连不上就失败换源，别默认重试 20 次卡死
	WGET_EXTRA="--no-hsts -t 2"
fi

fetch() {
	[ -n "$2" ] || return 1
	# -T 12：单个源最多等 12 秒就切换，避免某个源卡住时整体“假死”。
	# SHOW_PROGRESS=1 时保留 wget 进度输出，让用户看到下载在动而不是卡死。
	# shellcheck disable=SC2086
	if [ "${SHOW_PROGRESS:-0}" = "1" ]; then
		wget $WGET_EXTRA -T 12 -O "$2" "$1" 2>&1
	else
		wget $WGET_EXTRA -q -T 12 -O "$2" "$1" 2>/dev/null
	fi
}

fetch_release_json() {
	local tagurl="releases/latest"
	[ -n "$TAG" ] && tagurl="releases/tags/$TAG"
	local api="https://api.github.com/repos/$REPO/$tagurl"
	local out="$WORKDIR/release.json"
	local m custom_api

	rm -f "$out"
	# 国内网络下直连常超时：镜像优先，API 直连垫底兜底
	if [ "$NO_MIRROR" != "1" ]; then
		if [ -n "$MIRROR" ]; then
			# MIRROR 是域名前缀（https://xxx/），拼完整 api URL
			custom_api="$MIRROR$api"
			case "$MIRROR" in
				*api.github.com*) custom_api="${MIRROR%/}$api" ;;  # 兼容旧式带 /https://api.github.com 的写法
			esac
			info "  源：自定义 API 镜像 ..."
			if fetch "$custom_api" "$out" && [ -s "$out" ] && grep -q '"tag_name"' "$out"; then return 0; fi
			rm -f "$out"
		fi
		for m in $API_MIRRORS; do
			info "  源：$(echo "$m" | sed 's#https://##; s#/$##') ..."
			if fetch "$m$api" "$out" && [ -s "$out" ] && grep -q '"tag_name"' "$out"; then return 0; fi
			rm -f "$out"
		done
	fi
	info "  源：GitHub API 直连 ..."
	if fetch "$api" "$out" && [ -s "$out" ] && grep -q '"tag_name"' "$out"; then return 0; fi
	rm -f "$out"
	return 1
}

# 关键修复：不依赖 JSON 是否换行。先把全文读入缓冲，再按逗号拆字段，
# 逐个资产累积 name/size/digest，遇到 browser_download_url 输出。
# 这样单行的 GitHub 原始 JSON 与多行的镜像美化 JSON 都能正确解析。
extract_assets() {
	awk -v EXT="$PKG_EXT" -v ARCH="$ARCH" '
	{
		gsub(/\r/, "")
		buf = buf $0
	}
	END {
		n = split(buf, parts, ",")
		name=""; size="0"; digest=""
		for (i=1; i<=n; i++) {
			f = parts[i]
			if (match(f, /"name"[ \t]*:[ \t]*"[^"]+"/)) {
				s = substr(f, RSTART, RLENGTH); sub(/^"name"[ \t]*:[ \t]*"/, "", s); sub(/"$/, "", s); name=s
			}
			if (match(f, /"size"[ \t]*:[ \t]*[0-9]+/)) {
				s = substr(f, RSTART, RLENGTH); sub(/^"size"[ \t]*:[ \t]*/, "", s); size=s
			}
			if (match(f, /"digest"[ \t]*:[ \t]*"sha256:[0-9a-fA-F]+"/)) {
				s = substr(f, RSTART, RLENGTH); sub(/^.*sha256:/, "", s); sub(/"$/, "", s); digest=s
			}
			if (match(f, /"browser_download_url"[ \t]*:[ \t]*"[^"]+"/)) {
				s = substr(f, RSTART, RLENGTH); sub(/^"browser_download_url"[ \t]*:[ \t]*"/, "", s); sub(/"$/, "", s)
				if (s ~ ("\\." EXT "$") && index(tolower(s), tolower(ARCH)) > 0)
					print s "\t" size "\t" digest
				name=""; size="0"; digest=""
			}
		}
	}' "$1"
}

verify_download() {
	local file="$1" esize="$2" edigest="$3" actual
	[ -s "$file" ] || return 1
	case "$esize" in
		''|*[!0-9]*) esize=0 ;;
	esac
	if [ "$esize" -gt 0 ]; then
		actual=$(wc -c < "$file" | tr -d ' ')
		[ "$actual" = "$esize" ] || return 1
	fi
	if [ -n "$edigest" ] && command -v sha256sum >/dev/null 2>&1; then
		actual=$(sha256sum "$file" 2>/dev/null | awk '{print $1}')
		[ "$(echo "$actual" | tr 'A-Z' 'a-z')" = "$(echo "$edigest" | tr 'A-Z' 'a-z')" ] || return 1
	fi
	return 0
}

download_asset() {
	local url="$1" out="$2" esize="$3" edigest="$4" m src
	SHOW_PROGRESS=1
	# 国内网络下 GitHub 直连常超时：镜像优先，直连垫底兜底。
	# 每个源打印提示；单源 12 秒 + 最多 2 次尝试，失败快速换下一个。
	if [ "$NO_MIRROR" != "1" ]; then
		if [ -n "$MIRROR" ]; then
			src="自定义镜像"
			info "  源：$src ..."
			rm -f "$out"
			if fetch "$MIRROR$url" "$out" && verify_download "$out" "$esize" "$edigest"; then return 0; fi
			rm -f "$out"
		fi
		for m in $GITHUB_MIRRORS; do
			src=$(echo "$m" | sed 's#https://##; s#/$##')
			info "  源：$src ..."
			rm -f "$out"
			if fetch "$m$url" "$out" && verify_download "$out" "$esize" "$edigest"; then return 0; fi
			rm -f "$out"
		done
	fi
	src="GitHub 直连"
	info "  源：$src ..."
	rm -f "$out"
	if fetch "$url" "$out" && verify_download "$out" "$esize" "$edigest"; then return 0; fi
	rm -f "$out"
	SHOW_PROGRESS=0
	return 1
}

# 收集待安装/下载的包。设置全局变量 PKGS（空格分隔的本地路径）。
collect_packages() {
	local local_mode=0
	[ -n "$LOCAL_PKGS" ] && local_mode=1
	PKGS=""

	if [ "$local_mode" = "1" ]; then
		info "离线模式：使用本地包"
		local f
		for f in $LOCAL_PKGS; do
			[ -f "$f" ] || die "本地文件不存在：$f"
			PKGS="$PKGS $f"
		done
		return 0
	fi

	ARCH=$(detect_arch) || die "无法检测架构，请用 --arch 指定（如 aarch64_cortex-a53）"
	info "OpenWrt 版本：$(detect_version)"
	info "目标架构：$ARCH"
	info "包管理器：$PKG_MANAGER（包格式 .$PKG_EXT）"
	info "查询最新 Release（国内加速自动回退）..."
	mkdir -p "$WORKDIR"
	fetch_release_json || die "无法获取 Release 信息。可尝试 --mirror <前缀>，或手动下载包后用 --local 安装。"

	RELEASE_TAG=$(sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$WORKDIR/release.json" | head -n1)
	info "最新版本：$RELEASE_TAG"

	extract_assets "$WORKDIR/release.json" > "$WORKDIR/assets.tsv"
	[ -s "$WORKDIR/assets.tsv" ] || die "Release 中没有匹配架构 $ARCH 的 .$PKG_EXT 资产。"

	local url esize edigest name out
	while IFS="$(printf '\t')" read -r url esize edigest; do
		[ -n "$url" ] || continue
		name=$(basename "$url")
		# 安全网：元数据拿不到就拒绝安装，绝不装未校验的包
		case "$esize" in ''|*[!0-9]*) esize=0 ;; esac
		if [ "$esize" = "0" ] && [ -z "$edigest" ]; then
			die "无法获取 $name 的 size/digest，拒绝安装未校验的包。"
		fi
		info "下载 $name（期望 ${esize} 字节）..."
		out="$WORKDIR/$name"
		download_asset "$url" "$out" "$esize" "$edigest" \
			|| die "下载失败或校验不通过：$name。可手动下载后用 --local 安装。"
		PKGS="$PKGS $out"
	done < "$WORKDIR/assets.tsv"
	[ -n "$PKGS" ] || die "没有可安装的包。"
}

# ---------------------------------------------------------------- 功能
do_install() {
	log 安装 "PON/ONU 插件安装"
	collect_packages

	if [ "$ASSUME_YES" != "1" ]; then
		echo "即将安装以下包："
		local p
		for p in $PKGS; do info "- $(basename "$p")"; done
		printf '继续？[y/N] '
		local answer=""
		read_input answer || answer=""
		case "$answer" in y|Y|yes|YES) ;; *) echo "已取消"; return 0 ;; esac
	fi

	if [ "$DRY_RUN" = "1" ]; then
		log 安装 "--dry-run：下载与校验完成，未真正安装。"
		return 0
	fi

	# 注意：这里安装的是已下载到本地的包，不需要 apk/opkg update。
	# 更新远程源反而会因网络不通刷一堆 wget 错误，干扰安装。
	#
	# 升级场景：若已装旧版（其 LuCI 文件在错误路径 /luci-static/），先卸载
	# 同名包再装新的，否则旧文件残留、新文件路径不生效，界面仍 404。
	for name in "$PKG_LUCI" "$PKG_CLI"; do
		if pkg_list_installed "$name"; then
			info "检测到旧版 $name，先卸载以便干净升级..."
			pkg_remove "$name" >/dev/null 2>&1 || warn "卸载旧版 $name 失败，继续安装"
		fi
	done

	local p
	for p in $PKGS; do
		info "安装 $(basename "$p") ..."
		pkg_install_cmd "$p" || die "安装失败：$(basename "$p")"
	done

	# 兜底自愈：旧版 apk 包里的 pon-onu-backup-identity 没有执行位（源是 644，
	# 打包时 chmod -R a+rX 不会补上），导致备份报 Permission denied。
	# 新版包已修复，但这里再强制一次，确保从任何旧包升级过来都能立即用。
	if [ -f "$IDENTITY_HELPER" ]; then
		chmod 755 "$IDENTITY_HELPER" 2>/dev/null || warn "无法设置 $IDENTITY_HELPER 执行权限，备份身份镜像可能失败（可用 --skip-identity 只备份配置）"
	fi
	if [ -x /usr/sbin/pon-onu-backup ] || [ -f /usr/sbin/pon-onu-backup ]; then
		chmod 755 /usr/sbin/pon-onu-backup 2>/dev/null || true
	fi
	log 安装 "安装完成。LuCI 菜单：网络 → PON/ONU 备份管理；CLI：pon-onu-backup status"
}

do_download() {
	log 下载 "仅下载安装包（不安装）"
	ARCH=$(detect_arch) || die "无法检测架构，请用 --arch 指定"
	info "架构：$ARCH / 包格式：.$PKG_EXT"
	mkdir -p "$WORKDIR" "$DOWNLOAD_DIR"
	fetch_release_json || die "无法获取 Release 信息。"
	extract_assets "$WORKDIR/release.json" > "$WORKDIR/assets.tsv"
	[ -s "$WORKDIR/assets.tsv" ] || die "没有匹配架构 $ARCH 的 .$PKG_EXT 资产。"

	local url esize edigest name out
	while IFS="$(printf '\t')" read -r url esize edigest; do
		[ -n "$url" ] || continue
		name=$(basename "$url")
		out="$DOWNLOAD_DIR/$name"
		info "下载 $name -> $out"
		download_asset "$url" "$out" "$esize" "$edigest" || die "下载/校验失败：$name"
	done < "$WORKDIR/assets.tsv"
	log 下载 "完成，文件在 $DOWNLOAD_DIR"
	info "之后可用：sh install.sh --local $DOWNLOAD_DIR/*.${PKG_EXT}"
}

show_status() {
	log 状态 "PON/ONU 插件状态"
	info "系统标识：$(grep -m1 '^DISTRIB_ID=' /etc/openwrt_release 2>/dev/null | sed "s/^DISTRIB_ID=//; s/^['\"]//; s/['\"]$//" || echo unknown)"
	info "OpenWrt 版本：$(detect_version)"
	info "架构：$(detect_arch || echo 未知)"
	info "包管理器：$PKG_MANAGER（包格式 .$PKG_EXT）"
	if [ -n "$ARCH" ]; then info "指定架构：$ARCH"; fi
	echo
	if pkg_list_installed "$PKG_CLI"; then info "CLI  ($PKG_CLI)：已安装"; else info "CLI  ($PKG_CLI)：未安装"; fi
	if pkg_list_installed "$PKG_LUCI"; then info "LuCI ($PKG_LUCI)：已安装"; else info "LuCI ($PKG_LUCI)：未安装"; fi
	if [ -d "$BACKUP_DIR" ]; then
		info "备份目录：$BACKUP_DIR（$(ls -1 "$BACKUP_DIR" 2>/dev/null | wc -l) 个文件）"
	else
		info "备份目录：无"
	fi
	if command -v pon-onu-backup >/dev/null 2>&1; then
		info "命令版本：$(pon-onu-backup --version 2>/dev/null | head -n1)"
	fi
}

do_uninstall() {
	# do_uninstall <purge:0|1> <target:both|cli|luci>
	local do_purge="$1" target="$2"
	log 卸载 "PON/ONU 插件卸载"
	local list=""
	case "$target" in
		both) list="$PKG_LUCI $PKG_CLI" ;;
		cli)  list="$PKG_CLI" ;;
		luci) list="$PKG_LUCI" ;;
		*) die "内部错误：未知卸载目标 $target" ;;
	esac

	local installed=""
	local p
	for p in $list; do
		if [ "$DRY_RUN" = "1" ] || pkg_list_installed "$p"; then
			installed="$installed $p"
		fi
	done
	if [ -z "$installed" ] && [ "$DRY_RUN" != "1" ]; then
		log 卸载 "未检测到要卸载的包，无需操作。"
		return 0
	fi

	echo "将卸载：$installed"
	[ "$do_purge" = "1" ] && echo "并将删除：备份 $BACKUP_DIR、配置 $CONFIG_FILE、诊断包 $DEBUG_BUNDLE"

	if [ "$ASSUME_YES" != "1" ] && [ "$DRY_RUN" != "1" ]; then
		printf '继续？[y/N] '
		local answer=""
		read_input answer || answer=""
		case "$answer" in y|Y|yes|YES) ;; *) echo "已取消"; return 0 ;; esac
	fi

	if [ "$DRY_RUN" = "1" ]; then
		for p in $installed; do info "将执行：$PKG_MANAGER del/remove $p"; done
		[ "$do_purge" = "1" ] && info "将删除：$BACKUP_DIR $CONFIG_FILE $DEBUG_BUNDLE $IDENTITY_HELPER"
		return 0
	fi

	# 先删 LuCI（依赖 CLI），再删 CLI
	for p in $PKG_LUCI $PKG_CLI; do
		case " $installed " in
			*" $p "*) info "卸载 $p ..."; pkg_remove "$p" >/dev/null 2>&1 || warn "卸载 $p 失败（可能未安装或依赖问题）" ;;
		esac
	done

	if [ "$do_purge" = "1" ]; then
		info "清除备份与配置数据..."
		rm -rf "$BACKUP_DIR"
		rm -f "$CONFIG_FILE" "$DEBUG_BUNDLE" "$IDENTITY_HELPER"
	else
		info "已保留配置文件与备份（彻底清除请选“卸载并清除数据”）。"
	fi
	log 卸载 "卸载完成。"
}

uninstall_menu() {
	echo
	echo "  卸载选项："
	echo "    1) 卸载插件（保留配置和备份）"
	echo "    2) 卸载插件并清除所有数据（配置/备份/诊断包）"
	echo "    3) 仅卸载 LuCI 界面"
	echo "    4) 仅卸载 CLI 命令行工具"
	echo "    0) 返回上级菜单"
	printf '  请选择 [0-4]: '
	local c=""
	read_input c || c=0
	case "$c" in
		1) do_uninstall 0 both ;;
		2) do_uninstall 1 both ;;
		3) do_uninstall 0 luci ;;
		4) do_uninstall 0 cli ;;
		0) return 0 ;;
		*) info "无效选择。" ;;
	esac
	pause
}

show_menu() {
	echo
	echo "================================================"
	echo " PON/ONU 插件管理工具  (likz0421/openwrt-pon-onu-backup)"
	echo "================================================"
	info "设备：$(detect_version) / $(detect_arch || echo 未知) / $PKG_MANAGER"
	if pkg_list_installed "$PKG_CLI"; then cstat="已安装"; else cstat="未安装"; fi
	if pkg_list_installed "$PKG_LUCI"; then lstat="已安装"; else lstat="未安装"; fi
	info "状态：CLI [$cstat]   LuCI [$lstat]"
	echo
	echo "  1) 安装 / 更新插件"
	echo "  2) 卸载插件"
	echo "  3) 查看当前状态与版本"
	echo "  4) 下载安装包到本地（不安装，离线备用）"
	echo "  5) 查看使用说明"
	echo "  0) 退出"
	echo
	printf '  请选择 [0-5]: '
	local choice=""
	if ! read_input choice; then
		warn "非交互环境无法读取选择，默认执行安装（可加 --yes 或 --uninstall 等参数）。"
		do_install
		return 0
	fi
	case "$choice" in
		1) do_install; pause ;;
		2) uninstall_menu ;;
		3) show_status; pause ;;
		4) do_download; pause ;;
		5) show_help; pause ;;
		0) exit 0 ;;
		*) info "无效选择，请输入 0-5。" ;;
	esac
}

mkdir -p "$WORKDIR"

case "$MODE" in
	install)   do_install ;;
	download)  do_download ;;
	status)    show_status ;;
	uninstall) do_uninstall "$PURGE" both ;;
	menu)      show_menu ;;
esac

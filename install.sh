#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# 一键安装 pon-onu-backup + luci-app-pon-onu-backup
#
# 用法：
#   sh install.sh                          # 自动装最新 Release（国内加速自动回退）
#   sh install.sh --repo owner/repo        # 指定仓库
#   sh install.sh --tag v1.0.0             # 指定版本
#   sh install.sh --arch aarch64_cortex-a53# 指定架构（自动检测失败时用）
#   sh install.sh --local ./a.ipk ./b.ipk  # 离线安装本地 ipk
#   sh install.sh --mirror https://xxx/https://github.com/   # 自定义加速前缀
#   sh install.sh --no-mirror              # 只用 GitHub 直连
#   sh install.sh --yes                    # 跳过确认
#   sh install.sh --dry-run                # 只下载/解析，不调用 opkg（验证用）
#
# 环境变量（等价于命令行参数，便于自动化）：
#   PON_ONU_REPO, PON_ONU_TAG, PON_ONU_ARCH, PON_ONU_MIRROR, PON_ONU_NO_MIRROR
#
# 国内访问说明：
#   脚本依次尝试 直连 -> 多个加速镜像 -> 自定义镜像；每个镜像都用于
#   api.github.com（查版本）和 github.com（下 ipk）。镜像随时可能失效，
#   所以失败会立即切换下一个；全部失败时给出手动下载指引。

set -e

PKG_CLI=pon-onu-backup
PKG_LUCI=luci-app-pon-onu-backup
DEFAULT_REPO="likz0421/openwrt-pon-onu-backup"
WORKDIR=/tmp/pon-onu-backup-install
UA="pon-onu-backup-installer/1.0"

REPO="${PON_ONU_REPO:-$DEFAULT_REPO}"
TAG="${PON_ONU_TAG:-}"
ARCH="${PON_ONU_ARCH:-}"
MIRROR="${PON_ONU_MIRROR:-}"
NO_MIRROR="${PON_ONU_NO_MIRROR:-0}"
ASSUME_YES="${PON_ONU_YES:-0}"
DRY_RUN=0
LOCAL_IPKS=""

# 加速前缀：拼接在 https://github.com/... 前面。末尾保留斜杠。
# 注意：api.github.com 走同样的前缀时需改成对应的 API 镜像，脚本分别处理。
GITHUB_MIRRORS="
https://ghproxy.net/https://github.com/
https://gh-proxy.com/https://github.com/
https://ghfast.top/https://github.com/
https://github.moeyy.xyz/https://github.com/
https://ghproxy.cc/https://github.com/
"
API_MIRRORS="
https://ghproxy.net/https://api.github.com/
https://ghfast.top/https://api.github.com/
https://gh-proxy.com/https://api.github.com/
"

log()  { echo "[安装] $*"; }
warn() { echo "[警告] $*" >&2; }
die()  { echo "[错误] $*" >&2; exit 1; }

usage() {
	sed -n '2,24p' "$0" | sed 's/^# \{0,1\}//'
	exit 0
}

while [ $# -gt 0 ]; do
	case "$1" in
		--repo)    REPO="$2"; shift 2 ;;
		--tag)     TAG="$2"; shift 2 ;;
		--arch)    ARCH="$2"; shift 2 ;;
		--mirror)  MIRROR="$2"; shift 2 ;;
		--no-mirror) NO_MIRROR=1; shift ;;
		--yes|-y)  ASSUME_YES=1; shift ;;
		--dry-run) DRY_RUN=1; shift ;;
		--local)
			shift
			while [ $# -gt 0 ] && [ "${1#-}" = "$1" ]; do
				LOCAL_IPKS="$LOCAL_IPKS $1"; shift
			done
			;;
		-h|--help) usage ;;
		*) die "未知参数: $1（--help 查看用法）" ;;
	esac
done

# ---------------------------------------------------------------- 基础检查
for cmd in wget; do
	command -v "$cmd" >/dev/null 2>&1 || die "缺少 $cmd，请先安装：opkg/apk install wget"
done

# 自动检测包管理器：OpenWrt 24.10+/SNAPSHOT 用 apk（.apk 包），旧版用 opkg（.ipk 包）。
# 可通过 PKG_MANAGER=apk|opkg 环境变量强制指定。
# 保留调用方通过环境变量传入的值（不要先清空，否则强制指定永远失效）
PKG_MANAGER="${PKG_MANAGER:-}"
if [ -n "$PKG_MANAGER" ]; then
	# 校验强制值
	case "$PKG_MANAGER" in apk|opkg) ;; *) die "PKG_MANAGER 只能是 apk 或 opkg" ;; esac
elif command -v apk >/dev/null 2>&1; then
	PKG_MANAGER=apk
elif command -v opkg >/dev/null 2>&1; then
	PKG_MANAGER=opkg
fi

if [ "$PKG_MANAGER" = "apk" ]; then
	PKG_EXT=apk
	PKG_REPO_SUF="apk"
elif [ "$PKG_MANAGER" = "opkg" ]; then
	PKG_EXT=ipk
	PKG_REPO_SUF="ipk"
else
	if [ "$DRY_RUN" = "1" ]; then
		# dry-run 无包管理器时默认按 ipk 解析，便于离线验证
		PKG_MANAGER=opkg
		PKG_EXT=ipk
		PKG_REPO_SUF="ipk"
	else
		die "未检测到 apk 或 opkg，此脚本只能在 OpenWrt 上运行（--dry-run 除外）"
	fi
fi

pkg_install_cmd() {
	# pkg_install_cmd <file>
	if [ "$PKG_MANAGER" = "apk" ]; then
		apk add --allow-untrusted "$1"
	else
		opkg install --force-reinstall "$1"
	fi
}

pkg_update() {
	if [ "$PKG_MANAGER" = "apk" ]; then
		apk update >/dev/null 2>&1
	else
		opkg update >/dev/null 2>&1
	fi
}

# wget 在 OpenWrt 上通常是 busybox 版，参数与 GNU wget 不同；统一用 -O。
fetch() {
	# fetch <url> <output>
	[ -n "$2" ] || return 1
	wget -q -T 20 -O "$2" "$1" 2>/dev/null
}

# ---------------------------------------------------------------- 架构检测
detect_arch() {
	[ -n "$ARCH" ] && { echo "$ARCH"; return 0; }

	# OpenWrt ipk 的架构名非常具体（aarch64_cortex-a53 / aarch64_generic /
	# mipsel_24kc ...），uname -m 只能给出 aarch64 这种粗粒度，猜错就会下到
	# 不匹配的 ipk。因此 MUST 优先使用 OpenWrt 自己声明的 DISTRIB_ARCH。
	if [ -f /etc/openwrt_release ]; then
		local da
		da=$(grep -m1 '^DISTRIB_ARCH=' /etc/openwrt_release 2>/dev/null \
			| sed "s/^DISTRIB_ARCH=//; s/^['\"]//; s/['\"]$//")
		[ -n "$da" ] && { echo "$da"; return 0; }
	fi

	# 兜底：非 OpenWrt 或 /etc/openwrt_release 缺失时才按 CPU 猜测，
	# 并且尽量用 cpuinfo 里的具体 core 而不是笼统的 aarch64。
	local model cpu
	model=$(cat /proc/cpuinfo 2>/dev/null | grep -m1 -E '^(model name|Hardware|Processor|cpu model)' | sed 's/.*: *//')
	cpu=$(uname -m 2>/dev/null)

	case "$cpu" in
		aarch64|arm64)
			case "$model" in
				*Cortex-A53*|*cortex-a53*) echo "aarch64_cortex-a53" ;;
				*Cortex-A72*|*cortex-a72*) echo "aarch64_cortex-a72" ;;
				*Cortex-A73*|*cortex-a73*) echo "aarch64_cortex-a73" ;;
				*) echo "aarch64_generic" ;;
			esac
			;;
		x86_64|amd64)
			echo "x86_64"
			;;
		mipsel|mips)
			case "$model" in
				*24Kc*|*24K*) echo "mipsel_24kc" ;;
				*) echo "mipsel_24kc" ;;
			esac
			;;
		armv7l|armhf)
			echo "arm_cortex-a7_neon-vfpv4"
			;;
		*)
			return 1
			;;
	esac
}

# 读取 OpenWrt 版本信息，仅用于日志提示（不参与 ipk 选择，ipk 只认架构）
detect_version() {
	[ -f /etc/openwrt_release ] || { echo "unknown"; return 0; }
	local dv
	dv=$(grep -m1 '^DISTRIB_RELEASE=' /etc/openwrt_release 2>/dev/null \
		| sed "s/^DISTRIB_RELEASE=//; s/^['\"]//; s/['\"]$//")
	[ -n "$dv" ] && echo "$dv" || echo "unknown"
}

# --------------------------------------------------------- 下载 GitHub API
# 依次尝试直连与各镜像，成功后 release JSON 落在 $WORKDIR/release.json
fetch_release_json() {
	local tagurl="releases/latest"
	[ -n "$TAG" ] && tagurl="releases/tags/$TAG"
	local api="https://api.github.com/repos/$REPO/$tagurl"
	local out="$WORKDIR/release.json"
	local m custom_api

	rm -f "$out"

	# 直连
	if fetch "$api" "$out" && [ -s "$out" ] && grep -q '"tag_name"' "$out"; then
		return 0
	fi
	rm -f "$out"

	# 自定义镜像（API 前缀形式）
	if [ -n "$MIRROR" ] && [ "$NO_MIRROR" != "1" ]; then
		case "$MIRROR" in
			*api.github.com*) custom_api="${MIRROR%/}$api" ;;
			*) custom_api="$MIRROR$api" ;;
		esac
		if fetch "$custom_api" "$out" && [ -s "$out" ] && grep -q '"tag_name"' "$out"; then
			return 0
		fi
		rm -f "$out"
	fi

	# 内置 API 镜像
	if [ "$NO_MIRROR" != "1" ]; then
		for m in $API_MIRRORS; do
			if fetch "${m%/}$api" "$out" && [ -s "$out" ] && grep -q '"tag_name"' "$out"; then
				return 0
			fi
			rm -f "$out"
		done
	fi

	return 1
}

# 从 release JSON 中提取匹配当前包格式（.ipk / .apk）且匹配架构的下载地址。
# apk 资产在发布时也带架构名（如 pon-onu-backup-1.0.0-aarch64_cortex-a53.apk），
# apk add 不关心文件名，这样两种格式可以用同一套架构匹配逻辑。
extract_urls() {
	local ext="$PKG_EXT"
	tr ',' '\n' < "$1" \
		| sed -n "s/.*\"browser_download_url\"[[:space:]]*:[[:space:]]*\"\([^\"]*\\.${ext}\)\".*/\1/p" \
		| grep -i -- "$ARCH" || true
}

# 从 release JSON 取指定 URL 资产的期望 size 与 sha256（GitHub 会自动公布 digest）
asset_meta() {
	# asset_meta <release.json> <url>  -> 输出 "size sha256hex"
	local json="$1" url="$2" line size digest
	line=$(tr '{' '\n' < "$json" | grep -F "\"$url\"" | head -n1)
	size=$(echo "$line" | sed -n 's/.*"size"[[:space:]]*:[[:space:]]*\([0-9]*\).*/\1/p')
	digest=$(echo "$line" | sed -n 's/.*"digest"[[:space:]]*:[[:space:]]*"sha256:\([0-9a-fA-F]*\)".*/\1/p')
	echo "${size:-0} ${digest:-}"
}

# 校验下载文件：优先 SHA-256（GitHub digest），否则退回 size
verify_download() {
	# verify_download <file> <expected_size> <expected_sha256>
	local file="$1" esize="$2" edigest="$3" actual
	[ -s "$file" ] || return 1
	if [ "$esize" -gt 0 ]; then
		actual=$(wc -c < "$file" | tr -d ' ')
		[ "$actual" = "$esize" ] || return 1
	fi
	if [ -n "$edigest" ] && command -v sha256sum >/dev/null 2>&1; then
		actual=$(sha256sum "$file" 2>/dev/null | cut -d' ' -f1)
		[ "$(echo "$actual" | tr 'A-Z' 'a-z')" = "$(echo "$edigest" | tr 'A-Z' 'a-z')" ] || return 1
	fi
	return 0
}

# 下载（直连 -> 自定义镜像 -> 内置镜像），每个源下载后都校验完整性，
# 防止某些加速镜像截断内容导致装上损坏的包。
download_ipk() {
	local url="$1" out="$2" esize="$3" edigest="$4"
	rm -f "$out"

	if fetch "$url" "$out" && verify_download "$out" "$esize" "$edigest"; then return 0; fi
	rm -f "$out"

	if [ -n "$MIRROR" ] && [ "$NO_MIRROR" != "1" ]; then
		if fetch "$MIRROR$url" "$out" && verify_download "$out" "$esize" "$edigest"; then return 0; fi
		rm -f "$out"
	fi

	if [ "$NO_MIRROR" != "1" ]; then
		for m in $GITHUB_MIRRORS; do
			if fetch "$m$url" "$out" && verify_download "$out" "$esize" "$edigest"; then return 0; fi
			rm -f "$out"
		done
	fi
	return 1
}

# ------------------------------------------------------------------ 主流程
log "PON/ONU 一键安装脚本"
log "仓库: $REPO"

mkdir -p "$WORKDIR"

if [ -n "$LOCAL_IPKS" ]; then
	log "离线模式：使用本地安装包"
	log "包管理器: $PKG_MANAGER（包格式 .$PKG_EXT）"
	log "OpenWrt 版本: $(detect_version)"
	IPKS=""
	for f in $LOCAL_IPKS; do
		[ -f "$f" ] || die "本地文件不存在: $f"
		IPKS="$IPKS $f"
	done
else
	ARCH=$(detect_arch) || die "无法检测架构，请用 --arch 指定（如 aarch64_cortex-a53 / x86_64 / mipsel_24kc）"
	OWRT_VER=$(detect_version)
	log "OpenWrt 版本: $OWRT_VER"
	log "目标架构（来自 /etc/openwrt_release 的 DISTRIB_ARCH）: $ARCH"

	log "包管理器: $PKG_MANAGER（包格式 .$PKG_EXT）"
	log "查询最新 Release（国内加速自动回退）..."
	fetch_release_json \
		|| die "无法获取 Release 信息。国内网络请尝试：sh install.sh --mirror <你的镜像前缀>，或手动下载安装包后用 --local 安装。"

	RELEASE_TAG=$(sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$WORKDIR/release.json" | head -n1)
	log "最新版本: $RELEASE_TAG"

	URLS=$(extract_urls "$WORKDIR/release.json")
	[ -n "$URLS" ] || die "Release 中没有找到匹配架构 $ARCH 的 .$PKG_EXT 资产。请检查发布资产命名（应包含架构关键字）。"

	IPKS=""
	i=0
	for url in $URLS; do
		i=$((i+1))
		name=$(basename "$url")
		meta=$(asset_meta "$WORKDIR/release.json" "$url")
		esize=$(echo "$meta" | cut -d' ' -f1)
		edigest=$(echo "$meta" | cut -d' ' -f2)
		log "下载 $name（期望 ${esize} 字节）..."
		out="$WORKDIR/$name"
		download_ipk "$url" "$out" "$esize" "$edigest" \
			|| die "下载失败或校验不通过: $name。可手动下载后用 --local 安装。"
		IPKS="$IPKS $out"
	done
fi

if [ "$ASSUME_YES" != "1" ]; then
	echo "即将安装以下包："
	for ipk in $IPKS; do echo "  - $(basename "$ipk")"; done
	printf "继续？[y/N] "
	read -r answer
	case "$answer" in y|Y|yes|YES) ;; *) echo "已取消"; exit 0 ;; esac
fi

if [ "$DRY_RUN" = "1" ]; then
	log "--dry-run：跳过 $PKG_MANAGER 安装，下载与解析已完成。"
	exit 0
fi

log "更新软件源..."
pkg_update || warn "$PKG_MANAGER 更新软件源失败，继续尝试安装"

for ipk in $IPKS; do
	log "安装 $(basename "$ipk") ..."
	pkg_install_cmd "$ipk" || die "安装失败: $(basename "$ipk")"
done

log "安装完成。"
log "LuCI 菜单：网络 → PON/ONU 备份管理"
log "CLI: pon-onu-backup status"

#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# 一键卸载 pon-onu-backup + luci-app-pon-onu-backup
#
# 用法：
#   sh uninstall.sh              # 卸载两个包，保留备份与配置（默认）
#   sh uninstall.sh --purge      # 同时删除备份、配置与回滚数据
#   sh uninstall.sh --keep-config# 只删二进制，保留 /etc/config/pon-onu-backup
#   sh uninstall.sh --yes        # 跳过确认
#   sh uninstall.sh --dry-run    # 只打印将执行的操作
#
# 环境变量：PON_ONU_PURGE=1, PON_ONU_KEEP_CONFIG=1, PON_ONU_YES=1

set -e

PKG_CLI=pon-onu-backup
PKG_LUCI=luci-app-pon-onu-backup
BACKUP_DIR=/tmp/pon-onu-backup
CONFIG_FILE=/etc/config/pon-onu-backup
IDENTITY_HELPER=/usr/libexec/pon-onu-backup-identity
DEBUG_BUNDLE=/tmp/pon-debug.tar.gz

PURGE="${PON_ONU_PURGE:-0}"
KEEP_CONFIG="${PON_ONU_KEEP_CONFIG:-0}"
ASSUME_YES="${PON_ONU_YES:-0}"
DRY_RUN=0

log()  { echo "[卸载] $*"; }
warn() { echo "[警告] $*" >&2; }
die()  { echo "[错误] $*" >&2; exit 1; }

usage() {
	sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'
	exit 0
}

while [ $# -gt 0 ]; do
	case "$1" in
		--purge)       PURGE=1; shift ;;
		--keep-config) KEEP_CONFIG=1; shift ;;
		--yes|-y)      ASSUME_YES=1; shift ;;
		--dry-run)     DRY_RUN=1; shift ;;
		-h|--help)     usage ;;
		*) die "未知参数: $1（--help 查看用法）" ;;
	esac
done

if [ "$DRY_RUN" != "1" ]; then
	command -v opkg >/dev/null 2>&1 || die "缺少 opkg，此脚本只能在 OpenWrt 上运行（--dry-run 除外）"
fi

# 列出实际安装了哪些包
installed=""
for p in "$PKG_LUCI" "$PKG_CLI"; do
	if [ "$DRY_RUN" = "1" ] || opkg list-installed 2>/dev/null | grep -q "^$p "; then
		installed="$installed $p"
	fi
done

if [ -z "$installed" ]; then
	log "未检测到已安装的 pon-onu-backup / luci-app-pon-onu-backup，无需卸载。"
	exit 0
fi

echo "将卸载：$installed"
[ "$PURGE" = "1" ] && echo "并将删除：备份目录 $BACKUP_DIR、配置文件 $CONFIG_FILE、诊断包 $DEBUG_BUNDLE"
[ "$KEEP_CONFIG" = "1" ] && echo "将保留：$CONFIG_FILE"

if [ "$ASSUME_YES" != "1" ] && [ "$DRY_RUN" != "1" ]; then
	printf "继续？[y/N] "
	read -r answer
	case "$answer" in y|Y|yes|YES) ;; *) echo "已取消"; exit 0 ;; esac
fi

if [ "$DRY_RUN" = "1" ]; then
	for p in $installed; do log "opkg remove $p"; done
	[ "$PURGE" = "1" ] && log "rm -rf $BACKUP_DIR $CONFIG_FILE $DEBUG_BUNDLE $IDENTITY_HELPER"
	exit 0
fi

# 注意顺序：先删 LuCI（它依赖 CLI），再删 CLI
for p in "$PKG_LUCI" "$PKG_CLI"; do
	case " $installed " in
		*" $p "*)
			log "卸载 $p ..."
			opkg remove "$p" >/dev/null 2>&1 || warn "卸载 $p 失败（可能未安装或依赖问题）"
			;;
	esac
done

if [ "$PURGE" = "1" ]; then
	log "清除备份与配置数据..."
	rm -rf "$BACKUP_DIR"
	rm -f "$CONFIG_FILE" "$DEBUG_BUNDLE" "$IDENTITY_HELPER"
elif [ "$KEEP_CONFIG" != "1" ]; then
	# 默认：保留 /etc/config（opkg 对 conffiles 默认也会保留），只清临时数据
	log "保留配置文件与备份（如需彻底清除请加 --purge）。"
fi

log "卸载完成。"

#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# 在 Alpine edge 容器内运行：用 apk-tools 3.x 的 `apk mkpkg` 生成 v3 格式 apk 包。
#
# 关键：OpenWrt SNAPSHOT / 24.10+ 的 apk 是 **v3 格式**（ADBd 魔数），
# 与 Alpine 3.x 的 abuild 生成的 v2 格式（gzip 三段）不兼容——v2 包在
# OpenWrt 上会报 "v2 package format error"。必须 mkpkg 生成 v3。
#
# 依赖环境变量：ARCH（DISTRIB_ARCH）, TARGET（rust target）, WS（仓库挂载路径）
set -e
WS="${WS:-/ws}"
ARCH="${ARCH:?need ARCH}"
TARGET="${TARGET:?need TARGET}"
OUT="${OUT:-$WS/out}"
# 包版本由 CI 从 Release tag 注入；本地默认 1.0.0。
# 与 Cargo.toml / ipk 打包脚本保持一致，避免 CLI 报的版本与包名不符。
VERSION="${VERSION:-1.0.0}"

# Alpine edge 源（apk-tools 3.x 自带 mkpkg）。可用 APK_REPO_BASE 覆盖。
REPO_BASE="${APK_REPO_BASE:-https://dl-cdn.alpinelinux.org/alpine}"
cat > /etc/apk/repositories <<EOF
$REPO_BASE/edge/main
$REPO_BASE/edge/community
EOF
for i in 1 2 3 4 5; do
	apk add --no-cache apk-tools python3 >/dev/null 2>&1 && break
	sleep 2
done
apk --version | head -1
apk mkpkg --help 2>&1 | grep -q mkpkg || apk mkpkg --help >/dev/null 2>&1 || true

# mkpkg 的 arch 用真实 DISTRIB_ARCH：设备自身声明的名字，一定被它接受。
# （v3 mkpkg 不在构建机做架构检查，纯打包。）
echo "DISTRIB_ARCH=$ARCH -> apk arch=$ARCH"

# CLI payload
rm -rf /tmp/pcli && mkdir -p /tmp/pcli/usr/sbin /tmp/pcli/usr/libexec /tmp/pcli/etc/config
cp "$WS/pon-onu-backup/src/target/$TARGET/release/pon-onu-backup" /tmp/pcli/usr/sbin/
cp "$WS/pon-onu-backup/files/pon-onu-backup-identity" /tmp/pcli/usr/libexec/
cp "$WS/pon-onu-backup/files/pon-onu-backup.config" /tmp/pcli/etc/config/pon-onu-backup
# 关键：两个可执行文件必须显式 755。源文件 pon-onu-backup-identity 是 644，
# 而 `chmod -R a+rX` 的 X 只对目录或已带执行位的文件生效——会漏掉它，
# 导致备份时报 "Permission denied (os error 13)"。ipk 打包器显式设了 0o755，apk 必须对齐。
chmod 755 /tmp/pcli/usr/sbin/pon-onu-backup /tmp/pcli/usr/libexec/pon-onu-backup-identity
chmod 644 /tmp/pcli/etc/config/pon-onu-backup
chmod -R a+rX /tmp/pcli
# 自检：身份 helper 必须可执行，否则备份会报 Permission denied（os error 13）
[ -x /tmp/pcli/usr/libexec/pon-onu-backup-identity ] || {
	echo "FATAL: identity helper is not executable" >&2; exit 1;
}
[ -x /tmp/pcli/usr/sbin/pon-onu-backup ] || {
	echo "FATAL: CLI binary is not executable" >&2; exit 1;
}

# LuCI payload
# 关键：OpenWrt 官方 LuCI 包把 JS 放在 /www/luci-static/resources/view/...，
# uhttpd 把 URL /luci-static/ 映射到 /www/luci-static/。放到根目录
# /luci-static/ 会导致浏览器 404（main.js 加载失败）。
rm -rf /tmp/pluci && mkdir -p /tmp/pluci/usr/share/luci/menu.d /tmp/pluci/usr/share/rpcd/acl.d /tmp/pluci/www/luci-static/resources/view/pon-onu-backup /tmp/pluci/usr/lib/lua/luci/i18n
cp "$WS/luci-app-pon-onu-backup/root/usr/share/luci/menu.d/luci-app-pon-onu-backup.json" /tmp/pluci/usr/share/luci/menu.d/
cp "$WS/luci-app-pon-onu-backup/root/usr/share/rpcd/acl.d/luci-app-pon-onu-backup.json" /tmp/pluci/usr/share/rpcd/acl.d/
cp "$WS/luci-app-pon-onu-backup/htdocs/luci-static/resources/view/pon-onu-backup/main.js" /tmp/pluci/www/luci-static/resources/view/pon-onu-backup/
cp "$WS/luci-app-pon-onu-backup/htdocs/luci-static/resources/view/pon-onu-backup/style.css" /tmp/pluci/www/luci-static/resources/view/pon-onu-backup/

# 中文翻译：.po 必须编译成 .lmo 装进 LuCI 的 i18n 目录，否则界面回退英文。
# LuCI 不同版本认 zh-cn / zh_Hans / zh_cn，三种命名都装同一份。
PO="$WS/luci-app-pon-onu-backup/po/zh_Hans/pon-onu-backup.po"
if [ -f "$PO" ] && command -v python3 >/dev/null 2>&1; then
	python3 "$WS/scripts/po2lmo.py" "$PO" /tmp/pon-onu-backup.lmo
	for lang in zh-cn zh_Hans zh_cn; do
		cp /tmp/pon-onu-backup.lmo "/tmp/pluci/usr/lib/lua/luci/i18n/luci-app-pon-onu-backup.$lang.lmo"
	done
	echo "翻译 .lmo 已生成"
else
	echo "WARNING: 跳过翻译 .lmo（缺 python3 或 $PO）" >&2
fi
chmod -R a+rX /tmp/pluci

mkdir -p "$OUT"

# 生成 CLI 包（v3）
apk mkpkg \
	--info "name:pon-onu-backup" \
	--info "version:$VERSION" \
	--info "description:PON/ONU one-click manager, backup and restore" \
	--info "arch:$ARCH" \
	--info "license:GPL-2.0-only" \
	--files /tmp/pcli \
	--output "$OUT/pon-onu-backup-$VERSION-$ARCH.apk"

# 生成 LuCI 包（v3）：纯配置文件，与架构无关但仍带架构名便于按资产匹配
apk mkpkg \
	--info "name:luci-app-pon-onu-backup" \
	--info "version:$VERSION" \
	--info "description:LuCI web interface for pon-onu-backup" \
	--info "arch:$ARCH" \
	--info "license:GPL-2.0-only" \
	--files /tmp/pluci \
	--output "$OUT/luci-app-pon-onu-backup-$VERSION-$ARCH.apk"

echo "=== apk 产物 ==="
find "$OUT" -name '*.apk' -exec ls -lh {} \;

# 校验：v3 包魔数必须是 ADBd。
# 注意：不要在这里 apk add 安装做自检——交叉架构包（如构建机 x86_64 上
# 生成的 aarch64_cortex-a53 包）在构建机上无法安装，会误报失败。
# 包的安装兼容性由 CI 另一条同架构 job 和发布后的实际安装验证保证。
for f in "$OUT"/*.apk; do
	magic=$(dd if="$f" bs=1 count=4 2>/dev/null)
	[ "$magic" = "ADBd" ] || { echo "BAD apk v3 magic: $f = $magic" >&2; exit 1; }
	[ -s "$f" ] || { echo "empty apk package: $f" >&2; exit 1; }
done
echo "所有 apk v3 包自检通过（ADBd 魔数 + 非空）"

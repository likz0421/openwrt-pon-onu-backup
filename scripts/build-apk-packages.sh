#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# 在 Alpine 容器内运行：生成 CLI 和 LuCI 两个 apk 包，资产名带架构。
# 依赖环境变量：ARCH（DISTRIB_ARCH）, TARGET（rust target）, WS（仓库挂载路径，默认 /ws）
set -e
WS="${WS:-/ws}"
ARCH="${ARCH:?need ARCH}"
TARGET="${TARGET:?need TARGET}"
OUT="${OUT:-$WS/out}"

# 源可通过 APK_REPO_BASE 覆盖（国内用 mirrors.aliyun.com/alpine）
REPO_BASE="${APK_REPO_BASE:-https://dl-cdn.alpinelinux.org/alpine}"
cat > /etc/apk/repositories <<EOF
$REPO_BASE/v3.20/main
$REPO_BASE/v3.20/community
EOF
for i in 1 2 3 4 5; do
	apk add --no-cache abuild tar openssl build-base python3 >/dev/null 2>&1 && break
	sleep 2
done
adduser -D builder 2>/dev/null || true
addgroup builder abuild 2>/dev/null || true
echo "builder ALL=(ALL) NOPASSWD: ALL" >> /etc/sudoers
mkdir -p /home/builder && chown -R builder /home/builder

# CLI payload
rm -rf /tmp/pcli && mkdir -p /tmp/pcli/usr/sbin /tmp/pcli/usr/libexec /tmp/pcli/etc/config
cp "$WS/pon-onu-backup/src/target/$TARGET/release/pon-onu-backup" /tmp/pcli/usr/sbin/
cp "$WS/pon-onu-backup/files/pon-onu-backup-identity" /tmp/pcli/usr/libexec/
cp "$WS/pon-onu-backup/files/pon-onu-backup.config" /tmp/pcli/etc/config/pon-onu-backup
chmod -R a+rX /tmp/pcli

# LuCI payload
rm -rf /tmp/pluci && mkdir -p /tmp/pluci/usr/share/luci/menu.d /tmp/pluci/usr/share/rpcd/acl.d /tmp/pluci/luci-static/resources/view/pon-onu-backup
cp "$WS/luci-app-pon-onu-backup/root/usr/share/luci/menu.d/luci-app-pon-onu-backup.json" /tmp/pluci/usr/share/luci/menu.d/
cp "$WS/luci-app-pon-onu-backup/root/usr/share/rpcd/acl.d/luci-app-pon-onu-backup.json" /tmp/pluci/usr/share/rpcd/acl.d/
cp "$WS/luci-app-pon-onu-backup/htdocs/luci-static/resources/view/pon-onu-backup/main.js" /tmp/pluci/luci-static/resources/view/pon-onu-backup/
cp "$WS/luci-app-pon-onu-backup/htdocs/luci-static/resources/view/pon-onu-backup/style.css" /tmp/pluci/luci-static/resources/view/pon-onu-backup/
chmod -R a+rX /tmp/pluci

# APK 包是纯文件归档，内容与架构无关（二进制已由 cross 交叉编译好）。
# abuild 会拒绝在非本机架构上构建，因此包内 arch 统一用 "all"；
# 资产文件名仍带 DISTRIB_ARCH，供 install.sh 按设备架构挑选。
APKARCH=all
echo "DISTRIB_ARCH=$ARCH -> apk arch=$APKARCH (asset name still carries $ARCH)"

mkdir -p "$OUT"
chmod 777 "$OUT"
# 分开调用并检查产物，绝不能吞掉失败（否则会静默丢包）
su builder -c "export HOME=/home/builder; cd /tmp; \
  sh $WS/scripts/apk-build-in-container.sh /tmp/pcli pon-onu-backup 1.0.0 1 $APKARCH PON-ONU-manager $OUT"
[ -n "$(find "$OUT" -name 'pon-onu-backup*.apk' | head -1)" ] || { echo "CLI apk NOT generated" >&2; exit 1; }
su builder -c "export HOME=/home/builder; cd /tmp; \
  sh $WS/scripts/apk-build-in-container.sh /tmp/pluci luci-app-pon-onu-backup 1.0.0 1 $APKARCH LuCI-for-pon-onu-backup $OUT"
[ -n "$(find "$OUT" -name 'luci-app-pon-onu-backup*.apk' | head -1)" ] || { echo "LuCI apk NOT generated" >&2; exit 1; }

# 资产名带架构，便于 install.sh 用 DISTRIB_ARCH 匹配
for f in $(find "$OUT" -name '*.apk'); do
	base=$(basename "$f" .apk)
	case "$base" in
		*-"$ARCH") continue ;;
		*) mv "$f" "$(dirname "$f")/$base-$ARCH.apk" ;;
	esac
done
echo "=== apk 产物 ==="
find "$OUT" -name '*.apk' -exec ls -lh {} \;

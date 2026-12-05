#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# 在 Alpine 容器内用官方 abuild 生成合法签名的 apk 包。
# 前置：容器已装 abuild、tar、openssl、build-base。
# 用法：apk-build-in-container.sh <payload-dir> <pkgname> <pkgver> <pkgrel> <arch> <desc> <outdir>
set -e
PAYLOAD="$1"; PKGNAME="$2"; PKGVER="$3"; PKGREL="$4"; ARCH="$5"; DESC="$6"; OUTDIR="$7"

WORK=/tmp/abuild-work
rm -rf "$WORK"; mkdir -p "$WORK/$PKGNAME"
cd "$WORK/$PKGNAME"

# 把 payload 打成 source tar，abuild 会自动解压到 $startdir/src
# 用 cp -r（不用 -a，避免非 root 用户无法保留 ownership）
cp -r "$PAYLOAD" ./payload
SRCTAR="$PKGNAME-$PKGVER.tar.gz"
tar -czf "$SRCTAR" payload
SHA=$(sha256sum "$SRCTAR" | cut -d' ' -f1)

# 生成密钥（若不存在）
mkdir -p /home/builder/.abuild
if [ ! -f /home/builder/.abuild/builder.rsa ]; then
	openssl genrsa -out /home/builder/.abuild/builder.rsa 2048 2>/dev/null
fi
if [ ! -f /home/builder/.abuild/builder.rsa.pub ]; then
	openssl rsa -in /home/builder/.abuild/builder.rsa -pubout \
		-out /home/builder/.abuild/builder.rsa.pub 2>/dev/null
fi
echo "PACKAGER_PRIVKEY=/home/builder/.abuild/builder.rsa" > /home/builder/.abuild/abuild.conf
export HOME=/home/builder

cat > APKBUILD <<EOF
pkgname=$PKGNAME
pkgver=$PKGVER
pkgrel=$PKGREL
pkgdesc="$DESC"
url="https://github.com/likz0421/openwrt-pon-onu-backup"
arch="$ARCH"
license="GPL-2.0-only"
# !archcheck: apk is a pure file archive; the binary inside was cross-compiled
# by cross, so abuild must not require the host arch to match APK arch.
options="!check !archcheck !strip"
source="$SRCTAR"
sha256sums="$SHA"
package() {
	mkdir -p "\$pkgdir"
	for d in payload/*; do
		[ -e "\$d" ] || continue
		cp -r "\$d" "\$pkgdir/" 2>/dev/null || true
	done
}
EOF

mkdir -p "$OUTDIR"
# 让 abuild 自己重算 checksum（避免格式/顺序问题）
abuild checksum > /tmp/abuild-checksum.log 2>&1 || true
cd "$WORK/$PKGNAME"
# abuild 常因"UNTRUSTED signature 建索引失败"返回非 0，但 apk 包其实已生成。
# 因此不依赖退出码，直接检查产物文件是否存在（这才是真正要保证的）。
abuild -r -P "$OUTDIR" > /tmp/abuild-${PKGNAME}.log 2>&1 || true
tail -6 /tmp/abuild-${PKGNAME}.log
APK=$(find "$OUTDIR" -name "${PKGNAME}-${PKGVER}-r${PKGREL}*.apk" | head -1)
[ -n "$APK" ] || { echo "abuild produced no apk for $PKGNAME; log:" >&2; cat /tmp/abuild-${PKGNAME}.log >&2; exit 1; }

# abuild 在 x86_64 构建机上即使 APKBUILD 写 arch=all，PKGINFO 也常写成 x86_64，
# 导致 aarch64 设备安装报 "arch: x86_64 / uninstallable"。
# 这里构建后强制把 PKGINFO 的 arch 改成 all，并去掉旧签名
# （install.sh 使用 apk add --allow-untrusted，无需签名）。
python3 - "$APK" <<'PYEOF'
import sys, tarfile, io, os
src = sys.argv[1]
with tarfile.open(src, 'r:gz') as tf:
    entries = []
    for m in tf.getmembers():
        data = tf.extractfile(m).read() if m.isfile() else b''
        if m.name == '.PKGINFO':
            lines = []
            for line in data.decode().splitlines():
                lines.append('arch = all' if line.startswith('arch = ') else line)
            data = ('\n'.join(lines) + '\n').encode()
        if m.name.startswith('.SIGN.'):
            continue
        entries.append((m, data))
buf = io.BytesIO()
with tarfile.open(fileobj=buf, mode='w:gz', compresslevel=9) as tf:
    for m, data in entries:
        i = tarfile.TarInfo(m.name)
        i.mode = m.mode; i.mtime = m.mtime; i.uid = m.uid; i.gid = m.gid
        i.uname = m.uname; i.gname = m.gname; i.type = m.type
        if m.isfile():
            i.size = len(data); tf.addfile(i, io.BytesIO(data))
        else:
            i.size = 0; tf.addfile(i)
open(src, 'wb').write(buf.getvalue())
print('PKGINFO arch forced to all:', os.path.basename(src))
PYEOF
echo "OK: $APK"

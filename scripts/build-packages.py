#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""
把 cross 编译出的静态 musl 二进制打包成 OpenWrt 安装包。

- IPK（opkg，OpenWrt 24.10 及更早）：gzip 压缩的 tar，内含
    ./debian-binary, ./control.tar.gz, ./data.tar.gz
  control 文件字段与 OpenWrt 官方构建产物一致。
- APK（apk-tools，OpenWrt SNAPSHOT/25.x+）：三段 gzip 流拼接
    [签名段(空)] + [control 段(.PKGINFO)] + [data 段]
  OpenWrt 用 apk add --allow-untrusted 安装，无需签名。

用法：
  build-packages.py --bin <static-binary> --arch <DISTRIB_ARCH> \
      --version 1.0.0 --release 1 --outdir <dir> [--format ipk|apk|both]
"""
import argparse
import gzip
import io
import os
import sys
import tarfile
import time

PKG_CLI = "pon-onu-backup"
PKG_LUCI = "luci-app-pon-onu-backup"
VERSION = "1.0.0"
RELEASE = "1"


def tar_bytes(files, mtime=0):
    """Build a gzipped tar from a list of (archive_name, data_or_path, mode)."""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz", format=tarfile.GNU_FORMAT) as tf:
        for name, src, mode in files:
            data = src if isinstance(src, bytes) else open(src, "rb").read()
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mode = mode
            info.mtime = mtime
            info.uid = 0
            info.gid = 0
            info.uname = "root"
            info.gname = "root"
            tf.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def make_ipk(arch, version, release, binary, outdir):
    """Create an opkg .ipk: gzip tar with debian-binary/control/data."""
    full_ver = f"{version}-{release}"
    cli_control = "\n".join([
        f"Package: {PKG_CLI}",
        f"Version: {full_ver}",
        "Depends: libc",
        "License: GPL-2.0-only",
        "Section: net",
        f"Architecture: {arch}",
        "Installed-Size: 1024",
        f"Description:  PON/ONU one-click manager, backup and restore tool",
        " One-click internet setup, full UCI and board-identity backup/restore,",
        " live link status and self-update for OpenWrt PON/ONU plugins.",
        "",
    ]).encode()
    luci_control = "\n".join([
        f"Package: {PKG_LUCI}",
        f"Version: {full_ver}",
        f"Depends: {PKG_CLI}, luci-base",
        "License: GPL-2.0-only",
        "Section: luci",
        "Architecture: all",
        "Installed-Size: 128",
        "Description:  LuCI web interface for pon-onu-backup",
        "",
    ]).encode()

    def build(pkg, control_bytes, data_files):
        control_tar = tar_bytes([("./control", control_bytes, 0o644)], mtime=0)
        data_tar = tar_bytes(data_files, mtime=0)
        debian = b"2.0\n"
        # The .ipk itself is a gzip tar containing the three members.
        return tar_bytes([
            ("./debian-binary", debian, 0o644),
            ("./control.tar.gz", control_tar, 0o644),
            ("./data.tar.gz", data_tar, 0o644),
        ], mtime=0)

    cli_ipk = build(PKG_CLI, cli_control, [
        ("./usr/sbin/pon-onu-backup", binary, 0o755),
        ("./usr/libexec/pon-onu-backup-identity", IDENTITY_HELPER, 0o755),
        ("./etc/config/pon-onu-backup", DEFAULT_CONFIG, 0o644),
    ])
    luci_ipk = build(PKG_LUCI, luci_control, [
        ("./usr/share/luci/menu.d/luci-app-pon-onu-backup.json", MENU_JSON, 0o644),
        ("./usr/share/rpcd/acl.d/luci-app-pon-onu-backup.json", ACL_JSON, 0o644),
        ("./luci-static/resources/view/pon-onu-backup/main.js", LUCI_JS, 0o644),
        ("./luci-static/resources/view/pon-onu-backup/style.css", LUCI_CSS, 0o644),
    ])

    # 资产名都带架构，便于 install.sh 用 DISTRIB_ARCH 匹配。
    # 包内 control 的 Architecture 保持 all（LuCI 是纯脚本，确实通用）。
    names = {
        PKG_CLI: f"{PKG_CLI}_{version}-{release}_{arch}.ipk",
        PKG_LUCI: f"{PKG_LUCI}_{version}-{release}_{arch}.ipk",
    }
    for pkg, data in [(PKG_CLI, cli_ipk), (PKG_LUCI, luci_ipk)]:
        path = os.path.join(outdir, names[pkg])
        with open(path, "wb") as f:
            f.write(data)
        print(f"  生成 {path} ({len(data)} bytes)")
    return names


def make_apk(arch, version, release, binary, outdir):
    """Create an apk-tools v2 package (3 gzip streams, no signature)."""
    full_ver = f"{version}-r{release}"
    now = int(time.time())

    def pkginfo(pkg, depends, size, desc, install_size):
        lines = [
            f"pkgname = {pkg}",
            f"pkgver = {full_ver}",
            f"pkgdesc = {desc}",
            f"url = https://github.com/likz0421/openwrt-pon-onu-backup",
            f"builddate = {now}",
            f"packager = OpenWrt Package Builder <noreply@example.com>",
            f"size = {install_size}",
            f"arch = {'all' if pkg == PKG_LUCI else arch}",
            f"origin = {pkg}",
            "license = GPL-2.0-only",
        ]
        for dep in depends:
            lines.append(f"depend = {dep}")
        lines.append("")
        return "\n".join(lines).encode()

    def tar_segment(files):
        """A tar segment without end-of-archive records (for control)."""
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w", format=tarfile.GNU_FORMAT) as tf:
            for name, src, mode in files:
                data = src if isinstance(src, bytes) else open(src, "rb").read()
                info = tarfile.TarInfo(name)
                info.size = len(data)
                info.mode = mode
                info.mtime = now
                info.uid = 0
                info.gid = 0
                tf.addfile(info, io.BytesIO(data))
        # strip the two 512-byte null end records
        raw = buf.getvalue()
        end = raw.rstrip(b"\x00")
        return end

    def data_tar(files):
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w:gz", format=tarfile.GNU_FORMAT) as tf:
            for name, src, mode in files:
                data = src if isinstance(src, bytes) else open(src, "rb").read()
                info = tarfile.TarInfo(name)
                info.size = len(data)
                info.mode = mode
                info.mtime = now
                info.uid = 0
                info.gid = 0
                tf.addfile(info, io.BytesIO(data))
        return buf.getvalue()

    def build_apk(pkg, info, data_files):
        # signature segment: empty gzip stream (allowed with --allow-untrusted)
        sig = gzip.compress(b"", mtime=now)
        control = gzip.compress(tar_segment([(".PKGINFO", info, 0o644)]), mtime=now)
        data = data_tar(data_files)
        return sig + control + data

    cli_data = [
        ("usr/sbin/pon-onu-backup", binary, 0o755),
        ("usr/libexec/pon-onu-backup-identity", IDENTITY_HELPER, 0o755),
        ("etc/config/pon-onu-backup", DEFAULT_CONFIG, 0o644),
    ]
    luci_data = [
        ("usr/share/luci/menu.d/luci-app-pon-onu-backup.json", MENU_JSON, 0o644),
        ("usr/share/rpcd/acl.d/luci-app-pon-onu-backup.json", ACL_JSON, 0o644),
        ("luci-static/resources/view/pon-onu-backup/main.js", LUCI_JS, 0o644),
        ("luci-static/resources/view/pon-onu-backup/style.css", LUCI_CSS, 0o644),
    ]
    cli_info = pkginfo(PKG_CLI, ["libc"], len(binary),
                       "PON/ONU one-click manager, backup and restore", 1024)
    luci_info = pkginfo(PKG_LUCI, [PKG_CLI, "luci-base"], 4096,
                        "LuCI web interface for pon-onu-backup", 128)

    names = {
        PKG_CLI: f"{PKG_CLI}-{full_ver}-{arch}.apk",
        PKG_LUCI: f"{PKG_LUCI}-{full_ver}-{arch}.apk",
    }
    for pkg, data, info, files in [
        (PKG_CLI, build_apk(PKG_CLI, cli_info, cli_data), cli_info, cli_data),
        (PKG_LUCI, build_apk(PKG_LUCI, luci_info, luci_data), luci_info, luci_data),
    ]:
        path = os.path.join(outdir, names[pkg])
        with open(path, "wb") as f:
            f.write(data)
        print(f"  生成 {path} ({len(data)} bytes)")
    return names


# --- 这些文件由 workflow 在调用本脚本前从仓库注入（读环境变量指定路径）---
def load_injected():
    base = os.environ.get("PACKAGE_ASSETS_DIR", "")
    def rd(name, default=b""):
        p = os.path.join(base, name) if base else ""
        return open(p, "rb").read() if p and os.path.isfile(p) else default
    return (
        rd("pon-onu-backup-identity"),
        rd("pon-onu-backup.config"),
        rd("menu.json"),
        rd("acl.json"),
        rd("main.js"),
        rd("style.css"),
    )


IDENTITY_HELPER, DEFAULT_CONFIG, MENU_JSON, ACL_JSON, LUCI_JS, LUCI_CSS = load_injected()


def self_verify(outdir, names_ipk, names_apk):
    """Re-parse every generated package and assert its structure is valid."""
    import gzip as _gz
    import zlib

    def check_ipk(path, pkg):
        raw = open(path, "rb").read()
        assert raw[:2] == b"\x1f\x8b", f"{path}: not gzip"
        with tarfile.open(fileobj=io.BytesIO(raw), mode="r:gz") as outer:
            names = outer.getnames()
            for need in ("./debian-binary", "./control.tar.gz", "./data.tar.gz"):
                assert need in names, f"{path}: missing {need}"
            assert outer.extractfile("./debian-binary").read().strip() == b"2.0"
            ctrl = outer.extractfile("./control.tar.gz").read()
            with tarfile.open(fileobj=io.BytesIO(ctrl), mode="r:gz") as ct:
                text = ct.extractfile("./control").read().decode()
                assert f"Package: {pkg}" in text, f"{path}: bad control"
                for field in ("Version:", "Architecture:", "Description:"):
                    assert field in text, f"{path}: control missing {field}"

    def check_apk(path, pkg):
        raw = open(path, "rb").read()
        magic = b"\x1f\x8b\x08"
        bounds, i = [], 0
        while True:
            j = raw.find(magic, i)
            if j < 0:
                break
            bounds.append(j)
            i = j + 1
        bounds.append(len(raw))
        assert len(bounds) - 1 == 3, f"{path}: expected 3 gzip streams, got {len(bounds)-1}"
        parts = []
        for a, b in zip(bounds, bounds[1:]):
            dec = zlib.decompressobj(16 + zlib.MAX_WBITS)
            parts.append(dec.decompress(raw[a:b]))
        assert parts[0] == b"", f"{path}: signature segment not empty"
        ctrl = parts[1]
        pad = (512 - len(ctrl) % 512) % 512
        with tarfile.open(fileobj=io.BytesIO(ctrl + b"\x00" * (pad + 1024)), mode="r:") as ct:
            assert ".PKGINFO" in ct.getnames(), f"{path}: missing .PKGINFO"
            info = ct.extractfile(".PKGINFO").read().decode()
            assert f"pkgname = {pkg}" in info, f"{path}: bad PKGINFO"
            assert "pkgver =" in info and "arch =" in info
        assert parts[2][:3] == b"usr" or len(parts[2]) > 0, f"{path}: empty data"
        with tarfile.open(fileobj=io.BytesIO(parts[2]), mode="r:") as dt:
            assert dt.getnames(), f"{path}: empty data tar"

    for pkg, name in names_ipk.items():
        check_ipk(os.path.join(outdir, name), pkg)
        print(f"  [自检 OK] ipk {name}")
    for pkg, name in names_apk.items():
        check_apk(os.path.join(outdir, name), pkg)
        print(f"  [自检 OK] apk {name}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True, help="static pon-onu-backup binary")
    ap.add_argument("--arch", required=True, help="OpenWrt DISTRIB_ARCH")
    ap.add_argument("--version", default=VERSION)
    ap.add_argument("--release", default=RELEASE)
    ap.add_argument("--outdir", required=True)
    ap.add_argument("--format", choices=["ipk", "apk", "both"], default="both")
    args = ap.parse_args()

    if not os.path.isfile(args.bin):
        print(f"binary not found: {args.bin}", file=sys.stderr)
        sys.exit(1)
    os.makedirs(args.outdir, exist_ok=True)
    binary = open(args.bin, "rb").read()

    print(f"打包 arch={args.arch} version={args.version}-{args.release}")
    names_ipk = {}
    names_apk = {}
    if args.format in ("ipk", "both"):
        names_ipk = make_ipk(args.arch, args.version, args.release, binary, args.outdir)
    if args.format in ("apk", "both"):
        names_apk = make_apk(args.arch, args.version, args.release, binary, args.outdir)
    self_verify(args.outdir, names_ipk, names_apk)
    print("所有包结构自检通过")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""
把 cross 编译出的静态 musl 二进制打包成 OpenWrt .ipk（opkg）安装包。

ipk 结构对照 OpenWrt 官方 24.10 产物验证：gzip 压缩的 tar，内含
  ./debian-binary, ./control.tar.gz, ./data.tar.gz
control 字段与官方包一致（Package/Version/Depends/Architecture/Description...）。

.apk 包由 scripts/build-apk-packages.sh 在 Alpine 容器里用官方 abuild 生成
（已用真实 apk-tools 安装验证），不在此脚本处理。

用法：
  build-packages.py --bin <static-binary> --arch <DISTRIB_ARCH> \
      --version 1.0.0 --release 1 --outdir <dir>
"""
import argparse
import io
import os
import sys
import tarfile

# po2lmo 与本脚本同目录，用于把 .po 编译成 LuCI 运行时的 .lmo
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from po2lmo import parse_po, write_lmo  # noqa: E402

PKG_CLI = "pon-onu-backup"
PKG_LUCI = "luci-app-pon-onu-backup"

# LuCI 从 /usr/lib/lua/luci/i18n/<domain>.<lang>.lmo 加载翻译。
# 不同 LuCI 版本认 zh-cn / zh_Hans / zh_cn，三种命名都装上同一份目录。
LMO_LANGS = ("zh-cn", "zh_Hans", "zh_cn")


def build_lmo(po_path: str):
    """Compile the Chinese .po into .lmo bytes (empty when po missing)."""
    if not po_path or not os.path.isfile(po_path):
        print(f"  [warn] 未找到翻译文件 {po_path}，跳过 .lmo")
        return b""
    entries = parse_po(po_path)
    tmp = io.BytesIO()
    # write_lmo 走文件，这里用临时文件保持与工具一致
    import tempfile
    with tempfile.NamedTemporaryFile(suffix=".lmo", delete=False) as fh:
        tmp_path = fh.name
    try:
        write_lmo(entries, tmp_path)
        data = open(tmp_path, "rb").read()
    finally:
        os.unlink(tmp_path)
    print(f"  翻译 {po_path} -> {len(entries)} 条 .lmo ({len(data)} bytes)")
    return data


def tar_bytes(files, mtime=0):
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
    full_ver = f"{version}-{release}"
    cli_control = "\n".join([
        f"Package: {PKG_CLI}",
        f"Version: {full_ver}",
        "Depends: libc",
        "License: GPL-2.0-only",
        "Section: net",
        f"Architecture: {arch}",
        "Installed-Size: 1024",
        "Description:  PON/ONU one-click manager, backup and restore",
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

    def build(control_bytes, data_files):
        control_tar = tar_bytes([("./control", control_bytes, 0o644)], mtime=0)
        data_tar = tar_bytes(data_files, mtime=0)
        return tar_bytes([
            ("./debian-binary", b"2.0\n", 0o644),
            ("./control.tar.gz", control_tar, 0o644),
            ("./data.tar.gz", data_tar, 0o644),
        ], mtime=0)

    cli_ipk = build(cli_control, [
        ("./usr/sbin/pon-onu-backup", binary, 0o755),
        ("./usr/libexec/pon-onu-backup-identity", IDENTITY_HELPER, 0o755),
        ("./etc/config/pon-onu-backup", DEFAULT_CONFIG, 0o644),
    ])
    luci_ipk = build(luci_control, [
        ("./usr/share/luci/menu.d/luci-app-pon-onu-backup.json", MENU_JSON, 0o644),
        ("./usr/share/rpcd/acl.d/luci-app-pon-onu-backup.json", ACL_JSON, 0o644),
        # OpenWrt LuCI 静态资源在 /www/luci-static/（uhttpd 把 URL /luci-static/
        # 映射到此处）。放根目录 /luci-static/ 会导致浏览器 404。
        ("./www/luci-static/resources/view/pon-onu-backup/main.js", LUCI_JS, 0o644),
        ("./www/luci-static/resources/view/pon-onu-backup/style.css", LUCI_CSS, 0o644),
    ] + [
        # 中文翻译：.po 必须编译成 .lmo 并装到 LuCI 的 i18n 目录，
        # 否则界面回退英文（.po 本身不会被 LuCI 加载）。
        (f"./usr/lib/lua/luci/i18n/{PKG_LUCI}.{lang}.lmo", LMO_BYTES, 0o644)
        for lang in LMO_LANGS
        if LMO_BYTES
    ])

    # 资产名带架构，便于 install.sh 用 DISTRIB_ARCH 匹配（包内 Architecture
    # 保持 all，LuCI 是纯脚本，确实通用）。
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


# workflow 在调用前用 PACKAGE_ASSETS_DIR 注入这些文件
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

# 翻译源：优先环境变量，其次仓库默认路径（从仓库根目录调用时可用）
_PO_CANDIDATES = [
    os.environ.get("LUCI_PO", ""),
    os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
                 "luci-app-pon-onu-backup", "po", "zh_Hans", "pon-onu-backup.po"),
    "luci-app-pon-onu-backup/po/zh_Hans/pon-onu-backup.po",
]
_PO_PATH = next((p for p in _PO_CANDIDATES if p and os.path.isfile(p)), "")
LMO_BYTES = build_lmo(_PO_PATH)


def self_verify(outdir, names):
    """Re-parse every generated ipk and assert its structure is valid."""
    def check(path, pkg):
        raw = open(path, "rb").read()
        assert raw[:2] == b"\x1f\x8b", f"{path}: not gzip"
        with tarfile.open(fileobj=io.BytesIO(raw), mode="r:gz") as outer:
            names_in = outer.getnames()
            for need in ("./debian-binary", "./control.tar.gz", "./data.tar.gz"):
                assert need in names_in, f"{path}: missing {need}"
            assert outer.extractfile("./debian-binary").read().strip() == b"2.0"
            ctrl = outer.extractfile("./control.tar.gz").read()
            with tarfile.open(fileobj=io.BytesIO(ctrl), mode="r:gz") as ct:
                text = ct.extractfile("./control").read().decode()
                assert f"Package: {pkg}" in text, f"{path}: bad control"
                for field in ("Version:", "Architecture:", "Description:", "Depends:"):
                    assert field in text, f"{path}: control missing {field}"
            data = outer.extractfile("./data.tar.gz").read()
            with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as dt:
                assert dt.getnames(), f"{path}: empty data"

    for pkg, name in names.items():
        check(os.path.join(outdir, name), pkg)
        print(f"  [自检 OK] ipk {name}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--arch", required=True)
    ap.add_argument("--version", default="1.0.0")
    ap.add_argument("--release", default="1")
    ap.add_argument("--outdir", required=True)
    args = ap.parse_args()

    if not os.path.isfile(args.bin):
        print(f"binary not found: {args.bin}", file=sys.stderr)
        sys.exit(1)
    os.makedirs(args.outdir, exist_ok=True)
    binary = open(args.bin, "rb").read()

    print(f"打包 ipk arch={args.arch} version={args.version}-{args.release}")
    names = make_ipk(args.arch, args.version, args.release, binary, args.outdir)
    self_verify(args.outdir, names)
    print("所有 ipk 结构自检通过")


if __name__ == "__main__":
    main()

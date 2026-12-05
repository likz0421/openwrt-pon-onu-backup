# 开源发布与交付指南

本项目包含两个 OpenWrt 包和一个 GitHub Actions 发布流水线。本文说明如何把它开源到 GitHub，并让用户一键安装。

## 1. 准备 GitHub 仓库

当前环境没有 GitHub 凭证，无法代为推送。请在有凭证的机器上执行：

```sh
cd <项目目录>
git init
git add .
git commit -m "Initial release: PON/ONU one-click manager for OpenWrt"
git branch -M main
git remote add origin https://github.com/likz0421/openwrt-pon-onu-backup.git
git push -u origin main
```

在 GitHub 网页上确认仓库为 Public（开源）。

## 2. 修改默认仓库地址

把默认值替换成你自己的仓库（两处）：

- `pon-onu-backup/src/src/update.rs` → `DEFAULT_REPO`
- `pon-onu-backup/files/pon-onu-backup.config` → `option repo`
- `install.sh` → `DEFAULT_REPO`

例如都改成 `yourname/openwrt-pon-onu-backup`。

## 3. 发布第一个 Release（让一键安装可用）

一键安装脚本和 LuCI 在线更新都从 **GitHub Releases** 下载安装包，并按设备包管理器自动选择格式：**opkg 用 `.ipk`，apk（OpenWrt 24.10+/SNAPSHOT）用 `.apk`**。

1. 确认 `.github/workflows/release.yml` 里的 OpenWrt SDK 版本/架构匹配你的目标设备。SDK URL 来自 `https://downloads.openwrt.org/releases/<版本>/targets/<target>/<subtarget>/` 目录页里的 `openwrt-sdk-*.tar.zst` 文件名——gcc 版本和 `.tar.zst` 后缀必须与官方一致，写错会 404 导致构建失败。
   - `arch` 字段必须等于目标机 `/etc/openwrt_release` 的 `DISTRIB_ARCH`，`install.sh` 用它匹配 Release 里的 ipk 资产名。
   - 若 Actions 失败，到 Actions 页看具体步骤日志；最常见原因是 SDK URL 过期，或 feeds 里缺 `rust/host` 工具链。
2. 打 tag 触发构建：

   ```sh
   git tag v1.0.0
   git push origin v1.0.0
   ```

3. Actions 会按 `pkg_format: [ipk, apk]` 矩阵各交叉编译一次，产出（`<arch>` 为 `DISTRIB_ARCH`）：
   - `pon-onu-backup_1.0.0_<arch>.ipk` / `luci-app-pon-onu-backup_1.0.0.ipk`
   - `pon-onu-backup-1.0.0-<arch>.apk` / `luci-app-pon-onu-backup-1.0.0-<arch>.apk`
   - `SHA256SUMS`
4. 在 Actions 页面或 Actions 手动触发（`workflow_dispatch`）可重跑。

> 如果你的设备架构不在矩阵里，在 `release.yml` 的 `matrix.include` 里加一行即可（arch 名要与资产文件名里的一致，install.sh 用 `DISTRIB_ARCH` 匹配）。

## 4. 用户一键安装

用户只需在 OpenWrt 设备上：

```sh
wget -qO- https://raw.githubusercontent.com/likz0421/openwrt-pon-onu-backup/main/install.sh | sh
```

脚本自动检测包管理器：apk 设备下 `.apk`，opkg 设备下 `.ipk`（可用 `PKG_MANAGER=apk|opkg` 强制指定）。国内网络会自动走加速镜像回退；若全部失败，可手动下载安装包后：

```sh
# opkg 设备
sh install.sh --local ./pon-onu-backup_1.0.0_aarch64_cortex-a53.ipk ./luci-app-pon-onu-backup_1.0.0_aarch64_cortex-a53.ipk
# apk 设备
sh install.sh --local ./pon-onu-backup-1.0.0-aarch64_cortex-a53.apk ./luci-app-pon-onu-backup-1.0.0-aarch64_cortex-a53.apk
```

一键卸载：

```sh
wget -qO- https://raw.githubusercontent.com/likz0421/openwrt-pon-onu-backup/main/uninstall.sh | sh
# 彻底清除配置与备份
sh uninstall.sh --purge
```

## 5. LuCI 在线更新按钮

界面「网络 → PON/ONU 备份管理 → 在线更新」提供：

- **检查更新**：读取 GitHub Releases 最新版本
- **安装更新**：下载并校验 SHA-256 后，按设备包管理器（apk 或 opkg）安装全部对应格式包

国内访问逻辑：先直连，失败后按 `/etc/config/pon-onu-backup` 的 `mirror` 项依次回退（内置 ghproxy / ghfast / gh-proxy 等镜像）。设 `mirror` 为 `direct` 可关闭镜像。

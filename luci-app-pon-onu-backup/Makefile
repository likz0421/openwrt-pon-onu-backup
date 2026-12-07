# SPDX-License-Identifier: GPL-2.0-only

include $(TOPDIR)/rules.mk

LUCI_TITLE:=LuCI PON/ONU backup, restore and setup
LUCI_URL:=https://github.com/likz0421/openwrt-pon-onu-backup
LUCI_DEPENDS:=+pon-onu-backup +luci-base
PKG_VERSION:=1.0.14
PKG_RELEASE:=1

PKG_LICENSE:=GPL-2.0-only

include $(TOPDIR)/feeds/luci/luci.mk

# 翻译说明：luci.mk 会依据 po/zh_Hans/ 自动生成独立语言包
# luci-i18n-pon-onu-backup-zh-cn（.lmo 装在 /usr/lib/lua/luci/i18n/）。
# 预编译进固件时，需在 menuconfig 勾选该语言包（或勾选 Global build settings
# 里的简体中文），否则界面会退回英文。用 install.sh 安装的打包版不受此影响，
# 因为那条路径已把 .lmo 直接放进主包。

# call BuildPackage: feed scanner marker; luci.mk generates the package rules.

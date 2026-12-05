# SPDX-License-Identifier: GPL-2.0-only

include $(TOPDIR)/rules.mk

LUCI_TITLE:=LuCI PON/ONU backup, restore and setup
LUCI_URL:=https://github.com/likz0421/openwrt-pon-onu-backup
LUCI_DEPENDS:=+pon-onu-backup +luci-base
PKG_VERSION:=1.0.0
PKG_RELEASE:=1

PKG_LICENSE:=GPL-2.0-only

include $(TOPDIR)/feeds/luci/luci.mk

# call BuildPackage: feed scanner marker; luci.mk generates the package rules.

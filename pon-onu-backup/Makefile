# SPDX-License-Identifier: GPL-2.0-only

include $(TOPDIR)/rules.mk

PKG_NAME:=pon-onu-backup
PKG_VERSION:=1.0.14
PKG_RELEASE:=1
PKG_URL:=https://github.com/likz0421/openwrt-pon-onu-backup

PKG_LICENSE:=GPL-2.0-only
PKG_BUILD_DEPENDS:=rust/host
PKG_BUILD_PARALLEL:=1

include $(INCLUDE_DIR)/package.mk
include $(TOPDIR)/feeds/packages/lang/rust/rust-package.mk

define Package/pon-onu-backup
  SECTION:=net
  CATEGORY:=Network
  SUBMENU:=PON
  TITLE:=Backup, restore and setup tool for PON/ONU plugins
  DEPENDS:=$(RUST_ARCH_DEPENDS) +jshn +jsonfilter
endef

define Package/pon-onu-backup/description
 One-click internet setup, full configuration backup/restore (UCI configs and
 board identity images) and self-update for the pbs05 PON and naoki66 ONU
 OpenWrt plugin families.
endef

define Build/Prepare
	mkdir -p $(PKG_BUILD_DIR)
	$(CP) ./src/Cargo.toml ./src/Cargo.lock $(PKG_BUILD_DIR)/
	$(CP) ./src/src $(PKG_BUILD_DIR)/
endef

define Package/pon-onu-backup/conffiles
/etc/config/pon-onu-backup
endef

define Package/pon-onu-backup/install
	$(INSTALL_DIR) $(1)/usr/sbin
	$(INSTALL_BIN) $(PKG_INSTALL_DIR)/bin/pon-onu-backup $(1)/usr/sbin/
	$(INSTALL_DIR) $(1)/usr/libexec
	$(INSTALL_BIN) ./files/pon-onu-backup-identity $(1)/usr/libexec/pon-onu-backup-identity
	$(INSTALL_DIR) $(1)/etc/config
	$(INSTALL_DATA) ./files/pon-onu-backup.config $(1)/etc/config/pon-onu-backup
endef

$(eval $(call RustBinPackage,pon-onu-backup))
$(eval $(call BuildPackage,pon-onu-backup))

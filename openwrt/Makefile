include $(TOPDIR)/rules.mk

PKG_NAME:=eudormia
PKG_VERSION:=0.2.0
PKG_RELEASE:=1

PKG_SOURCE_PROTO:=git
PKG_SOURCE_URL:=https://github.com/lugu/eudormia.git
PKG_SOURCE_VERSION:=v$(PKG_VERSION)

PKG_MAINTAINER:=Ludovic Guegan <https://lugu.dev>
PKG_LICENSE:=MIT OR Apache-2.0
PKG_LICENSE_FILES:=LICENSE-MIT LICENSE-APACHE

PKG_BUILD_DEPENDS:=rust/host
PKG_BUILD_PARALLEL:=1

include $(INCLUDE_DIR)/package.mk
include $(TOPDIR)/feeds/packages/lang/rust/rust-package.mk

define Package/eudormia
  SECTION:=net
  CATEGORY:=Network
  TITLE:=Router-level Wind-Down and bedtime Rest schedules
  URL:=https://eudormia.org/
  DEPENDS:=$(RUST_ARCH_DEPENDS) +kmod-nft-core
endef

define Package/eudormia/description
  Eudormia is a zero-polling Rust daemon for OpenWrt routers.
  It enforces evening Wind-Down progressive latency and bedtime Rest
  schedules using nftables and optional Traffic Control (tc) + sch_netem.

  Optional packages for Wind-Down latency shaping and adaptive domain sets:
    - kmod-sched-netem
    - tc-tiny (or tc-full)
    - dnsmasq-full (replaces dnsmasq)
endef

define Package/eudormia/conffiles
/etc/eudormia.toml
/tmp/dnsmasq.d/eudormia.conf
endef

define Package/eudormia/install
	$(INSTALL_DIR) $(1)/usr/bin
	$(INSTALL_BIN) $(PKG_INSTALL_DIR)/bin/eudormia $(1)/usr/bin/eudormia

	$(INSTALL_DIR) $(1)/etc/init.d
	$(INSTALL_BIN) $(PKG_BUILD_DIR)/openwrt/eudormia.init $(1)/etc/init.d/eudormia

	$(INSTALL_DIR) $(1)/etc
	$(INSTALL_CONF) $(PKG_BUILD_DIR)/eudormia.toml.example $(1)/etc/eudormia.toml

	$(INSTALL_DIR) $(1)/tmp/dnsmasq.d
	$(INSTALL_CONF) $(PKG_BUILD_DIR)/openwrt/dnsmasq-eudormia.conf $(1)/tmp/dnsmasq.d/eudormia.conf
endef

$(eval $(call RustBinPackage,eudormia))
$(eval $(call BuildPackage,eudormia))

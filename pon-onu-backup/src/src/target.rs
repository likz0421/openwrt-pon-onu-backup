// SPDX-License-Identifier: GPL-2.0-only

//! Definitions of what belongs to the "pon" and "onu" plugin families.
//!
//! Facts verified from the two upstream repositories:
//!
//! * `pbs05/openwrt-pon-userspace` installs `/etc/config/pon`,
//!   `/etc/config/iptv` and `/etc/config/airoha-pon-debug`.
//! * `naoki66/OpenWrt_ONU_CONFIG` (a fork of the former) installs
//!   `/etc/config/pon`, `/etc/config/airoha-pon-debug`,
//!   `/etc/config/onu-internet`, `/etc/config/onu-iptv` and
//!   `/etc/config/onu-voice`.
//! * Both store board identity/calibration images in the `pon_data` targets
//!   declared by `/etc/board.json`, accessed through
//!   `/usr/libexec/airoha-pon-data read|write <target>`.

use std::fmt;
use std::str::FromStr;

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    /// pbs05/openwrt-pon-userspace: pon, iptv, airoha-pon-debug
    Pon,
    /// naoki66/OpenWrt_ONU_CONFIG: pon, onu-*, airoha-pon-debug
    Onu,
    /// Both families; shared configs are deduplicated.
    All,
}

impl Target {
    pub const ALL: [Target; 3] = [Target::Pon, Target::Onu, Target::All];

    pub fn name(self) -> &'static str {
        match self {
            Target::Pon => "pon",
            Target::Onu => "onu",
            Target::All => "all",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Target::Pon => "PON (pbs05/openwrt-pon-userspace)",
            Target::Onu => "ONU (naoki66/OpenWrt_ONU_CONFIG)",
            Target::All => "PON + ONU",
        }
    }

    /// UCI package names owned by this target.
    ///
    /// `pon` and `airoha-pon-debug` are shared by both families; they are
    /// included in each individual backup so a single-family restore works.
    ///
    /// `network` and `firewall` are included because the user's working
    /// setup creates a VLAN 802.1Q device on `pon0` and a PPPoE `wan`
    /// interface there. Restoring only the PON identity would leave the box
    /// registered on the OLT but with no working internet connection.
    pub fn uci_packages(self) -> &'static [&'static str] {
        match self {
            Target::Pon => &["pon", "iptv", "airoha-pon-debug", "network", "firewall"],
            Target::Onu => &[
                "pon",
                "onu-internet",
                "onu-iptv",
                "onu-voice",
                "airoha-pon-debug",
                "network",
                "firewall",
            ],
            Target::All => &[
                "pon",
                "iptv",
                "airoha-pon-debug",
                "onu-internet",
                "onu-iptv",
                "onu-voice",
                "network",
                "firewall",
            ],
        }
    }

    /// The concrete families selected by `All`.
    pub fn families(self) -> Vec<Target> {
        match self {
            Target::Pon => vec![Target::Pon],
            Target::Onu => vec![Target::Onu],
            Target::All => vec![Target::Pon, Target::Onu],
        }
    }

    /// Whether `other`'s configuration overlaps with this backup.
    pub fn accepts(self, other: Target) -> bool {
        match self {
            Target::All => true,
            _ => self == other,
        }
    }
}

impl FromStr for Target {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pon" => Ok(Target::Pon),
            "onu" => Ok(Target::Onu),
            "all" | "both" => Ok(Target::All),
            other => Err(Error::InvalidArgument(format!(
                "unknown target '{}'; expected pon, onu or all",
                other
            ))),
        }
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_targets_case_insensitively() {
        assert_eq!("pon".parse::<Target>().unwrap(), Target::Pon);
        assert_eq!("ONU".parse::<Target>().unwrap(), Target::Onu);
        assert_eq!(" All ".parse::<Target>().unwrap(), Target::All);
        assert_eq!("both".parse::<Target>().unwrap(), Target::All);
        assert!("wifi".parse::<Target>().is_err());
    }

    #[test]
    fn uci_packages_cover_verified_configs() {
        assert_eq!(
            Target::Pon.uci_packages(),
            &["pon", "iptv", "airoha-pon-debug", "network", "firewall"]
        );
        assert!(Target::Onu.uci_packages().contains(&"onu-internet"));
        assert!(Target::Onu.uci_packages().contains(&"onu-voice"));
        assert!(Target::Onu.uci_packages().contains(&"network"));
        assert!(Target::All.uci_packages().contains(&"iptv"));
        assert!(Target::All.uci_packages().contains(&"onu-voice"));
        assert!(Target::All.uci_packages().contains(&"network"));
        assert!(Target::All.uci_packages().contains(&"firewall"));
    }

    #[test]
    fn all_expands_to_both_families() {
        assert_eq!(Target::All.families(), vec![Target::Pon, Target::Onu]);
        assert_eq!(Target::Pon.families(), vec![Target::Pon]);
    }

    #[test]
    fn accept_rules() {
        assert!(Target::All.accepts(Target::Pon));
        assert!(Target::Pon.accepts(Target::Pon));
        assert!(!Target::Pon.accepts(Target::Onu));
    }
}

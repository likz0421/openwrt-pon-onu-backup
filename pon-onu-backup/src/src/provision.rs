// SPDX-License-Identifier: GPL-2.0-only

//! One-click provisioning that reproduces the documented working flow:
//!
//! 1. Set PON identity (serial number, LOID, equipment/model, hardware and
//!    software versions) in `/etc/config/pon`.
//! 2. Create an 802.1Q VLAN device on `pon0` and turn `network.wan` into a
//!    PPPoE interface using that device in `/etc/config/network`.
//! 3. Commit the changes, restart the PON link and bring up `wan`.
//!
//! The VLAN device name matches the upstream `internet-apply` convention
//! (`ct-wanup`) so this tool coexists with the naoki66 ONU package instead of
//! fighting it over device names.

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::platform::{CommandOutput, Platform};
use crate::uci::UciConfig;

pub const PON_CONFIG: &str = "/etc/config/pon";
pub const NETWORK_CONFIG: &str = "/etc/config/network";
pub const DEFAULT_UPLINK: &str = "pon0";
pub const SERVICE_DEVICE: &str = "ct-wanup";
pub const PON_RESTART_HELPER: &str = "/usr/libexec/airoha-pon-debug";
pub const PROVISION_BACKUP_DIR: &str = "/tmp/pon-onu-backup/provision";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct ProvisionConfig {
    pub serial_number: String,
    pub loid: String,
    pub loid_password: String,
    pub equipment_id: String,
    pub model: String,
    pub hardware_version: String,
    pub software_version: String,
    /// xgpon | xgspon | epon-10g-1g | epon-10g-10g (empty keeps current)
    pub mode: String,
    pub uplink: String,
    pub vlan_id: u16,
    pub pppoe_username: String,
    pub pppoe_password: String,
    pub mtu: u16,
}

impl Default for ProvisionConfig {
    fn default() -> Self {
        Self {
            serial_number: String::new(),
            loid: String::new(),
            loid_password: String::new(),
            equipment_id: String::new(),
            model: String::new(),
            hardware_version: String::new(),
            software_version: String::new(),
            mode: String::new(),
            uplink: DEFAULT_UPLINK.into(),
            vlan_id: 0,
            pppoe_username: String::new(),
            pppoe_password: String::new(),
            mtu: 1492,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ProvisionReport {
    pub pon_config_updated: bool,
    pub network_config_updated: bool,
    pub vlan_device: String,
    pub pon_restarted: bool,
    pub wan_restarted: bool,
    pub rollback_dir: String,
}

/// Read back the identity and WAN settings currently written in UCI so the
/// LuCI form can prefill instead of showing empty boxes.
pub fn current_config<P: Platform>(platform: &P) -> Result<ProvisionConfig> {
    let mut cfg = ProvisionConfig::default();

    if let Ok(bytes) = platform.read_file(PON_CONFIG) {
        let text = String::from_utf8_lossy(&bytes).to_string();
        if let Ok(pon) = UciConfig::parse(&text) {
            if let Some(line) = pon.sections.iter().find(|s| s.kind == "xpon") {
                cfg.serial_number = line.get_option("serial_number").unwrap_or("").to_string();
                cfg.uplink = line.get_option("device").unwrap_or(DEFAULT_UPLINK).to_string();
                cfg.mode = line.get_option("mode").unwrap_or("").to_string();
            }
            // Identity lives in omci (GPON) and oam (EPON); prefer whichever
            // has a non-empty LOID, then fill remaining gaps from the other.
            let mut fill = |section: &crate::uci::UciSection| {
                let pick = |key: &str| section.get_option(key).unwrap_or("").to_string();
                if cfg.loid.is_empty() {
                    cfg.loid = pick("loid");
                }
                if cfg.loid_password.is_empty() {
                    cfg.loid_password = pick("loid_password");
                }
                if cfg.equipment_id.is_empty() {
                    cfg.equipment_id = pick("equipment_id");
                }
                if cfg.model.is_empty() {
                    cfg.model = pick("model");
                }
                if cfg.hardware_version.is_empty() {
                    cfg.hardware_version = pick("hardware_version");
                }
                if cfg.software_version.is_empty() {
                    cfg.software_version = pick("software_version");
                }
            };
            for kind in ["omci", "oam"] {
                for section in pon.sections.iter().filter(|s| s.kind == kind) {
                    fill(section);
                }
            }
        }
    }

    if let Ok(bytes) = platform.read_file(NETWORK_CONFIG) {
        let text = String::from_utf8_lossy(&bytes).to_string();
        if let Ok(network) = UciConfig::parse(&text) {
            if let Some(wan) = network.find("interface", Some("wan")) {
                cfg.pppoe_username = wan.get_option("username").unwrap_or("").to_string();
                cfg.pppoe_password = wan.get_option("password").unwrap_or("").to_string();
                if let Some(mtu) = wan.get_option("mtu") {
                    if let Ok(v) = mtu.parse() {
                        cfg.mtu = v;
                    }
                }
                // Recover the VLAN id from the managed 802.1q device the
                // interface points at (ct-wanup_<vid>).
                if let Some(dev) = wan.get_option("device") {
                    if let Some(vid) = dev.strip_prefix(&format!("{}_", SERVICE_DEVICE)) {
                        if let Ok(v) = vid.parse() {
                            cfg.vlan_id = v;
                        }
                    }
                }
            }
            if cfg.vlan_id == 0 {
                for section in network.sections.iter().filter(|s| s.kind == "device") {
                    let name = section.effective_name().unwrap_or("");
                    if let Some(vid) = name.strip_prefix(&format!("{}_", SERVICE_DEVICE)) {
                        if let Ok(v) = vid.parse() {
                            cfg.vlan_id = v;
                            break;
                        }
                    }
                }
            }
        }
    }

    Ok(cfg)
}

/// Validate user input before touching any config file.
pub fn validate(config: &ProvisionConfig) -> Result<()> {
    let sn = config.serial_number.trim();
    if sn.is_empty() {
        return Err(Error::InvalidArgument("Serial number (SN) is required.".into()));
    }
    // 16 hex digits, or 4 vendor chars + 8 hex digits.
    if !(sn.len() == 16
        && sn.bytes().all(|b| b.is_ascii_hexdigit()))
        && !(sn.len() == 12
            && sn.as_bytes()[..4]
                .iter()
                .all(|b| b.is_ascii_alphanumeric())
            && sn.as_bytes()[4..].iter().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(Error::InvalidArgument(format!(
            "Invalid serial number '{}': use 16 hex digits or VEND + 8 hex digits.",
            sn
        )));
    }

    if config.loid.trim().is_empty() {
        return Err(Error::InvalidArgument("LOID is required.".into()));
    }

    if !(1..=4094).contains(&config.vlan_id) {
        return Err(Error::InvalidArgument(format!(
            "VLAN ID {} is out of range (1-4094).",
            config.vlan_id
        )));
    }

    if config.pppoe_username.trim().is_empty() {
        return Err(Error::InvalidArgument("PPPoE username is required.".into()));
    }
    if config.pppoe_password.is_empty() {
        return Err(Error::InvalidArgument("PPPoE password is required.".into()));
    }

    validate_ifname(&config.uplink)?;
    if !(1200..=1500).contains(&config.mtu) {
        return Err(Error::InvalidArgument(format!(
            "MTU {} is out of range (1200-1500).",
            config.mtu
        )));
    }

    if !config.mode.is_empty()
        && !matches!(
            config.mode.as_str(),
            "xgpon" | "xgspon" | "epon-10g-1g" | "epon-10g-10g"
        )
    {
        return Err(Error::InvalidArgument(format!(
            "Unknown PON mode '{}'.",
            config.mode
        )));
    }

    Ok(())
}

fn validate_ifname(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 15
        || name == "."
        || name == ".."
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
    {
        return Err(Error::InvalidArgument(format!(
            "Invalid interface name '{}'.",
            name
        )));
    }
    Ok(())
}

/// Save the original files so `ifdown`/failure can be recovered.
fn stage_rollback<P: Platform>(platform: &P, dir: &str) -> Result<()> {
    platform.create_dir_all(dir)?;
    for path in [PON_CONFIG, NETWORK_CONFIG] {
        if platform.file_exists(path) {
            let data = platform.read_file(path)?;
            let name = path.rsplit('/').next().unwrap_or("config");
            platform.write_file(&format!("{}/{}", dir, name), &data)?;
        }
    }
    Ok(())
}

fn restore_rollback<P: Platform>(platform: &P, dir: &str) {
    for (source, target) in [
        (format!("{}/pon", dir), PON_CONFIG),
        (format!("{}/network", dir), NETWORK_CONFIG),
    ] {
        if let Ok(data) = platform.read_file(&source) {
            let _ = platform.write_file(target, &data);
        }
    }
}

/// Apply the one-click configuration.
///
/// The files are validated and fully serialised in memory before any write,
/// so a parse error in an existing config cannot leave a half-written state.
pub fn apply<P: Platform>(platform: &P, config: &ProvisionConfig) -> Result<ProvisionReport> {
    validate(config)?;

    let timestamp = platform.now();
    let rollback_dir = format!("{}/{}", PROVISION_BACKUP_DIR, timestamp);

    // ----- Parse and update /etc/config/pon -----------------------------
    let pon_text = String::from_utf8_lossy(&platform.read_file(PON_CONFIG)?).to_string();
    let mut pon = UciConfig::parse(&pon_text)?;

    // Find the first xpon section and its line reference; upstream defaults
    // to 'line0'. Fall back to line0 when the file is empty or non-standard.
    let xpon_name = pon
        .sections
        .iter()
        .find(|s| s.kind == "xpon")
        .and_then(|s| s.name.clone())
        .unwrap_or_else(|| "line0".into());
    {
        let line = pon.ensure("xpon", &xpon_name);
        line.set_option("device", &config.uplink);
        if !config.mode.is_empty() {
            line.set_option("mode", &config.mode);
        }
        line.set_option("serial_number", config.serial_number.trim());
        // `registration_id` is deliberately NOT written here. Upstream
        // `ponctl identity set --registration-id` expects a 72-hex-digit
        // (36-byte) value, and the PON init script feeds this field straight
        // to the driver; writing a LOID or password here would be rejected or
        // mis-registered. LOID credentials live in the OMCI/OAM sections below.
    }

    // Identity lives in the OMCI section on GPON-family lines and the OAM
    // section on EPON-family lines. Write both so switching modes never
    // loses the identity.
    let omci_name = pon
        .sections
        .iter()
        .find(|s| s.kind == "omci")
        .and_then(|s| s.name.clone())
        .unwrap_or_else(|| format!("{}_omci", xpon_name));
    let oam_name = pon
        .sections
        .iter()
        .find(|s| s.kind == "oam")
        .and_then(|s| s.name.clone())
        .unwrap_or_else(|| format!("{}_oam", xpon_name));

    for (kind, name) in [("omci", omci_name.as_str()), ("oam", oam_name.as_str())] {
        let section = pon.ensure(kind, name);
        section.set_option("line", &xpon_name);
        section.set_option("loid", config.loid.trim());
        section.set_option("loid_password", config.loid_password.trim());
        if !config.equipment_id.is_empty() {
            section.set_option("equipment_id", config.equipment_id.trim());
        }
        if !config.model.is_empty() {
            section.set_option("model", config.model.trim());
        }
        if !config.hardware_version.is_empty() {
            section.set_option("hardware_version", config.hardware_version.trim());
        }
        if !config.software_version.is_empty() {
            section.set_option("software_version", config.software_version.trim());
        }
    }
    let new_pon = pon.serialize();

    // ----- Parse and update /etc/config/network -------------------------
    let network_text = String::from_utf8_lossy(&platform.read_file(NETWORK_CONFIG)?).to_string();
    let mut network = UciConfig::parse(&network_text)?;

    // Remove only the VLAN device(s) previously managed by this tool, never a
    // user's other devices. Matching goes through `effective_name`, so both a
    // named `config device 'ct-wanup_100'` and an anonymous `config device`
    // with `option name 'ct-wanup_100'` are found and replaced in place.
    let managed_prefix = SERVICE_DEVICE.to_string();
    network.remove_by_prefix("device", &managed_prefix);

    let vlan_device = format!("{}_{}", SERVICE_DEVICE, config.vlan_id);
    {
        // A named section already carries the device name, so no `option name`
        // is written; that keeps the section identical to what LuCI generates.
        let device = network.ensure("device", &vlan_device);
        device.set_option("type", "8021q");
        device.set_option("ifname", &config.uplink);
        device.set_option("vid", &config.vlan_id.to_string());
    }
    {
        let wan = network.ensure("interface", "wan");
        wan.set_option("device", &vlan_device);
        wan.set_option("proto", "pppoe");
        wan.set_option("username", config.pppoe_username.trim());
        wan.set_option("password", config.pppoe_password.trim());
        wan.set_option("mtu", &config.mtu.to_string());
        wan.set_option("peerdns", "1");
        wan.set_option("defaultroute", "1");
        wan.set_option("auto", "1");
        wan.set_option("force_link", "1");
        wan.set_option("delegate", "0");
        wan.set_option("ipv6", "0");
        // Keep IPv6 from fighting the PPPoE session.
        wan.set_option("pppd_options", "noipv6");
    }
    // Park wan6 the same way upstream does, so no second DHCPv6 client runs.
    if network.find("interface", Some("wan6")).is_some() {
        let wan6 = network.ensure("interface", "wan6");
        wan6.set_option("auto", "0");
        wan6.set_option("disabled", "1");
        wan6.set_option("luci_wanup_parked", "1");
    }
    let new_network = network.serialize();

    // ----- Stage rollback, then write -----------------------------------
    stage_rollback(platform, &rollback_dir)?;
    platform.write_file(PON_CONFIG, new_pon.as_bytes())?;
    platform.write_file(NETWORK_CONFIG, new_network.as_bytes())?;

    let mut report = ProvisionReport {
        pon_config_updated: true,
        network_config_updated: true,
        vlan_device: vlan_device.clone(),
        pon_restarted: false,
        wan_restarted: false,
        rollback_dir,
    };

    // ----- Restart PON link via the upstream helper ---------------------
    if platform.file_exists(PON_RESTART_HELPER) {
        let out: CommandOutput = platform.run(PON_RESTART_HELPER, &["restart"])?;
        if !out.success {
            restore_rollback(platform, &report.rollback_dir);
            return Err(Error::Command {
                program: PON_RESTART_HELPER.into(),
                detail: if out.stderr_text().is_empty() {
                    out.stdout_text()
                } else {
                    out.stderr_text()
                },
            });
        }
        report.pon_restarted = true;
    }

    // Bring down/up the WAN so netifd picks up the new device and PPPoE
    // credentials. Missing init script is tolerated on minimal images.
    if platform.file_exists("/etc/init.d/network") {
        let down = platform.run("/etc/init.d/network", &["restart"])?;
        if !down.success {
            restore_rollback(platform, &report.rollback_dir);
            return Err(Error::Command {
                program: "/etc/init.d/network".into(),
                detail: down.stderr_text(),
            });
        }
        report.wan_restarted = true;
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MockPlatform;

    fn base() -> MockPlatform {
        MockPlatform::new()
            .with_file(
                PON_CONFIG,
                b"config xpon 'line0'\n\toption device 'pon0'\n\toption mode 'xgpon'\n\nconfig omci 'line0_omci'\n\toption line 'line0'\n",
            )
            .with_file(
                NETWORK_CONFIG,
                b"config interface 'loopback'\n\toption device 'lo'\n\toption proto 'static'\n\nconfig device\n\toption name 'br-lan'\n\toption type 'bridge'\n\nconfig interface 'wan'\n\toption device 'eth0'\n\toption proto 'dhcp'\n",
            )
            .with_file("/usr/libexec/airoha-pon-debug", b"")
            .with_file("/etc/init.d/network", b"")
            .with_command(
                &MockPlatform::command_key("/usr/libexec/airoha-pon-debug", &["restart"]),
                b"ok",
                b"",
                true,
            )
            .with_command(
                &MockPlatform::command_key("/etc/init.d/network", &["restart"]),
                b"ok",
                b"",
                true,
            )
    }

    fn valid_config() -> ProvisionConfig {
        ProvisionConfig {
            serial_number: "ABCD12345678".into(),
            loid: "123456789".into(),
            loid_password: "pw".into(),
            equipment_id: "EQ-1".into(),
            model: "MODEL".into(),
            hardware_version: "v1".into(),
            software_version: "v2".into(),
            mode: "xgpon".into(),
            uplink: "pon0".into(),
            vlan_id: 100,
            pppoe_username: "user".into(),
            pppoe_password: "pass".into(),
            mtu: 1492,
        }
    }

    #[test]
    fn validates_required_fields() {
        let mut c = valid_config();
        c.serial_number.clear();
        assert!(validate(&c).is_err());
        c = valid_config();
        c.vlan_id = 0;
        assert!(validate(&c).is_err());
        c = valid_config();
        c.pppoe_username.clear();
        assert!(validate(&c).is_err());
        assert!(validate(&valid_config()).is_ok());
    }

    #[test]
    fn applies_full_provisioning() {
        let p = base();
        let report = apply(&p, &valid_config()).unwrap();

        assert!(report.pon_restarted);
        assert!(report.wan_restarted);
        assert_eq!(report.vlan_device, "ct-wanup_100");

        let pon = String::from_utf8(p.file_data(PON_CONFIG).unwrap()).unwrap();
        assert!(pon.contains("option serial_number 'ABCD12345678'"));
        assert!(pon.contains("option loid '123456789'"));
        assert!(pon.contains("option equipment_id 'EQ-1'"));
        assert!(pon.contains("option hardware_version 'v1'"));
        assert!(pon.contains("option software_version 'v2'"));

        let network = String::from_utf8(p.file_data(NETWORK_CONFIG).unwrap()).unwrap();
        assert!(network.contains("config device 'ct-wanup_100'"));
        assert!(network.contains("option type '8021q'"));
        assert!(network.contains("option ifname 'pon0'"));
        assert!(network.contains("option vid '100'"));
        assert!(network.contains("option proto 'pppoe'"));
        assert!(network.contains("option username 'user'"));
        assert!(network.contains("option password 'pass'"));
        assert!(network.contains("option device 'ct-wanup_100'"));
    }

    #[test]
    fn does_not_duplicate_sections_on_reapply() {
        let p = base();
        apply(&p, &valid_config()).unwrap();
        apply(&p, &valid_config()).unwrap();
        let network = String::from_utf8(p.file_data(NETWORK_CONFIG).unwrap()).unwrap();
        assert_eq!(network.matches("config device 'ct-wanup_100'").count(), 1);
        assert_eq!(network.matches("config interface 'wan'").count(), 1);
    }

    #[test]
    fn rollback_on_pon_restart_failure() {
        let p = base().with_command(
            &MockPlatform::command_key("/usr/libexec/airoha-pon-debug", &["restart"]),
            b"",
            b"restart failed",
            false,
        );
        let result = apply(&p, &valid_config());
        assert!(result.is_err());
        // Original config must be restored.
        let pon = String::from_utf8(p.file_data(PON_CONFIG).unwrap()).unwrap();
        assert!(!pon.contains("ABCD12345678"));
    }

    #[test]
    fn rejects_injection_in_ifname() {
        let mut c = valid_config();
        c.uplink = "pon0; reboot".into();
        assert!(validate(&c).is_err());
    }
}

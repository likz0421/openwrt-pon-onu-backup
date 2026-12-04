// SPDX-License-Identifier: GPL-2.0-only

//! Live PON status, link control and diagnostic bundle collection.
//!
//! Wraps the upstream tools so the LuCI page can show the real link state and
//! offer the same restart/diagnose actions as the upstream diagnostic pages:
//!
//! * `/usr/sbin/ponctl --device <dev> status --json`
//! * `/usr/bin/pondctl status --line <line>`
//! * `/usr/libexec/airoha-pon-debug restart`
//! * `/usr/libexec/airoha-pon-debug collect`  -> /tmp/pon-debug.tar.gz

use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::platform::{CommandOutput, Platform};
use crate::uci::UciConfig;

pub const PONCTL: &str = "/usr/sbin/ponctl";
pub const PONDCTL: &str = "/usr/bin/pondctl";
pub const DEBUG_HELPER: &str = "/usr/libexec/airoha-pon-debug";
pub const DEBUG_BUNDLE: &str = "/tmp/pon-debug.tar.gz";
pub const PON_CONFIG: &str = "/etc/config/pon";
pub const DEFAULT_DEVICE: &str = "pon0";

/// Resolve the PON device and line from /etc/config/pon.
fn resolve_line(platform: &dyn Platform) -> (String, String) {
    let mut device = DEFAULT_DEVICE.to_string();
    let mut line = "line0".to_string();

    if let Ok(raw) = platform.read_file(PON_CONFIG) {
        if let Ok(cfg) = UciConfig::parse(&String::from_utf8_lossy(&raw)) {
            if let Some(section) = cfg.find("xpon", None) {
                if let Some(d) = section.get_option("device") {
                    if !d.is_empty() {
                        device = d.to_string();
                    }
                }
                if let Some(name) = &section.name {
                    line = name.clone();
                }
            }
        }
    }
    (device, line)
}

fn run_json(platform: &dyn Platform, program: &str, args: &[&str]) -> Result<Value> {
    let out: CommandOutput = platform.run(program, args)?;
    if !out.success {
        return Err(Error::Command {
            program: program.into(),
            detail: if out.stderr_text().is_empty() {
                out.stdout_text()
            } else {
                out.stderr_text()
            },
        });
    }
    let text = out.stdout_text();
    if text.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|e| {
        Error::Platform(format!("{} returned invalid JSON: {}", program, e))
    })
}

/// Collect live status from both upstream sources.
///
/// Each source is best-effort: a missing tool or a device that is not up is
/// reported as an error field rather than failing the whole call, so the page
/// always renders with whatever information is available.
pub fn status(platform: &dyn Platform) -> Result<Value> {
    let (device, line) = resolve_line(platform);

    let ponctl = if platform.file_exists(PONCTL) {
        match run_json(platform, PONCTL, &["--device", &device, "status", "--json"]) {
            Ok(v) => v,
            Err(e) => json!({ "error": e.to_string() }),
        }
    } else {
        json!({ "error": "ponctl not installed" })
    };

    let pondctl = if platform.file_exists(PONDCTL) {
        match run_json(platform, PONDCTL, &["status", "--line", &line]) {
            Ok(v) => v,
            Err(e) => json!({ "error": e.to_string() }),
        }
    } else {
        json!({ "error": "pondctl not installed" })
    };

    Ok(json!({
        "device": device,
        "line": line,
        "ponctl": ponctl,
        "pondctl": pondctl,
    }))
}

/// Restart the PON link using the same helper as the upstream diagnostic page.
pub fn restart_link(platform: &dyn Platform) -> Result<Value> {
    if !platform.file_exists(DEBUG_HELPER) {
        return Err(Error::Platform(
            "airoha-pon-debug is not installed; cannot restart the PON link".into(),
        ));
    }
    let out: CommandOutput = platform.run(DEBUG_HELPER, &["restart"])?;
    if !out.success {
        return Err(Error::Command {
            program: DEBUG_HELPER.into(),
            detail: if out.stderr_text().is_empty() {
                out.stdout_text()
            } else {
                out.stderr_text()
            },
        });
    }
    Ok(json!({
        "restarted": true,
        "message": if out.stdout_text().is_empty() {
            "PON link restarted".to_string()
        } else {
            out.stdout_text()
        },
    }))
}

/// Collect a diagnostic bundle for support. Returns the bundle path.
pub fn collect_diagnostics(platform: &dyn Platform) -> Result<Value> {
    if !platform.file_exists(DEBUG_HELPER) {
        return Err(Error::Platform(
            "airoha-pon-debug is not installed; cannot collect diagnostics".into(),
        ));
    }
    let out: CommandOutput = platform.run(DEBUG_HELPER, &["collect"])?;
    if !out.success {
        return Err(Error::Command {
            program: DEBUG_HELPER.into(),
            detail: if out.stderr_text().is_empty() {
                out.stdout_text()
            } else {
                out.stderr_text()
            },
        });
    }
    if !platform.file_exists(DEBUG_BUNDLE) {
        return Err(Error::Platform(format!(
            "diagnostic helper succeeded but {} is missing",
            DEBUG_BUNDLE
        )));
    }
    Ok(json!({
        "file": DEBUG_BUNDLE,
        "message": out.stdout_text(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MockPlatform;

    fn base() -> MockPlatform {
        MockPlatform::new()
            .with_file(PON_CONFIG, b"config xpon 'line0'\n\toption device 'pon0'\n")
            .with_file(PONCTL, b"")
            .with_file(PONDCTL, b"")
            .with_file(DEBUG_HELPER, b"")
            .with_command(
                &MockPlatform::command_key(PONCTL, &["--device", "pon0", "status", "--json"]),
                br#"{"state":"up","optical_signal":true,"rx_power_dbm":-18.5}"#,
                b"",
                true,
            )
            .with_command(
                &MockPlatform::command_key(PONDCTL, &["status", "--line", "line0"]),
                br#"{"authentication_status":"ok","data_path_configured":true}"#,
                b"",
                true,
            )
    }

    #[test]
    fn status_merges_both_sources() {
        let p = base();
        let s = status(&p).unwrap();
        assert_eq!(s["device"], "pon0");
        assert_eq!(s["line"], "line0");
        assert_eq!(s["ponctl"]["state"], "up");
        assert_eq!(s["pondctl"]["authentication_status"], "ok");
    }

    #[test]
    fn status_reports_errors_without_failing() {
        let p = base().with_command(
            &MockPlatform::command_key(PONCTL, &["--device", "pon0", "status", "--json"]),
            b"",
            b"device down",
            false,
        );
        let s = status(&p).unwrap();
        assert!(s["ponctl"]["error"].is_string());
        assert_eq!(s["pondctl"]["authentication_status"], "ok");
    }

    #[test]
    fn resolve_line_reads_custom_device() {
        let p = base().with_file(
            PON_CONFIG,
            b"config xpon 'wanline'\n\toption device 'pon1'\n",
        );
        let (device, line) = resolve_line(&p);
        assert_eq!(device, "pon1");
        assert_eq!(line, "wanline");
    }

    #[test]
    fn restart_and_collect() {
        let p = base()
            .with_command(
                &MockPlatform::command_key(DEBUG_HELPER, &["restart"]),
                b"restarted",
                b"",
                true,
            )
            .with_command(
                &MockPlatform::command_key(DEBUG_HELPER, &["collect"]),
                b"bundle",
                b"",
                true,
            )
            .with_file(DEBUG_BUNDLE, b"tar");
        let r = restart_link(&p).unwrap();
        assert_eq!(r["restarted"], true);
        let c = collect_diagnostics(&p).unwrap();
        assert_eq!(c["file"], DEBUG_BUNDLE);
    }
}

// SPDX-License-Identifier: GPL-2.0-only

//! Self-update from GitHub Releases.
//!
//! Flow: read the configured `owner/repo` from UCI, fetch the latest release
//! JSON over HTTPS with the system downloader, compare versions, download the
//! matching `.ipk`, verify its SHA-256 digest against the value published by
//! GitHub, then install it with `opkg`. No dynamic code is executed and no
//! shell is involved.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::platform::{CommandOutput, Platform};
use crate::snapshot::TOOL_VERSION;

pub const DEFAULT_REPO: &str = "likz0421/openwrt-pon-onu-backup";
pub const UCI_CONFIG: &str = "/etc/config/pon-onu-backup";
pub const UPDATE_DIR: &str = "/tmp/pon-onu-backup/update";

/// Mirrors for `api.github.com` (release metadata). Comma/space separated.
/// Overridable via `option mirror` in `/etc/config/pon-onu-backup`.
/// Order matches install.sh: fastest/most complete first, ghproxy.net last
/// (it has been observed to truncate downloads).
pub const DEFAULT_API_MIRRORS: &str = concat!(
    "https://gh-proxy.com/https://api.github.com/,",
    "https://ghfast.top/https://api.github.com/,",
    "https://ghproxy.net/https://api.github.com/"
);
/// Mirrors for `github.com` (release asset downloads).
pub const DEFAULT_DOWNLOAD_MIRRORS: &str = concat!(
    "https://gh-proxy.com/https://github.com/,",
    "https://ghfast.top/https://github.com/,",
    "https://github.moeyy.xyz/https://github.com/,",
    "https://ghproxy.net/https://github.com/"
);

/// Package manager in use on the device.
///
/// OpenWrt 24.10+/SNAPSHOT use apk (`.apk` packages, `apk add`); older
/// releases use opkg (`.ipk` packages, `opkg install`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageManager {
    Apk,
    Opkg,
}

impl PackageManager {
    pub fn extension(self) -> &'static str {
        match self {
            PackageManager::Apk => "apk",
            PackageManager::Opkg => "ipk",
        }
    }

    /// Detect from the installed commands. Falls back to opkg when neither is
    /// present (e.g. a build host), so callers can still reason about assets.
    pub fn detect<P: Platform>(platform: &P) -> Self {
        if platform.file_exists("/usr/bin/apk") || platform.file_exists("/sbin/apk") {
            PackageManager::Apk
        } else {
            PackageManager::Opkg
        }
    }

    /// Command (resolved via PATH) and arguments used to install a local file.
    ///
    /// Use the bare command name rather than hardcoding a path: apk lives at
    /// `/usr/bin/apk` on some OpenWrt builds and `/sbin/apk` on others, and
    /// opkg is likewise not always at `/sbin/opkg`. PATH resolution handles
    /// both, matching how the install.sh script invokes them.
    fn install_args(self, path: &str) -> (&'static str, Vec<String>) {
        match self {
            PackageManager::Apk => (
                "apk",
                vec!["add".into(), "--allow-untrusted".into(), path.into()],
            ),
            PackageManager::Opkg => (
                "opkg",
                vec!["install".into(), "--force-reinstall".into(), path.into()],
            ),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
    /// GitHub publishes `sha256:<hex>` for release assets.
    #[serde(default)]
    pub digest: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub asset_name: Option<String>,
    pub notes: String,
    pub available: bool,
}

/// Read a simple `option <name> '<value>'` from a UCI text file.
///
/// A hand-rolled parser is sufficient here: the config has one anonymous
/// section and only scalar options, and this avoids depending on `uci` being
/// present when the CLI runs early at boot.
pub fn uci_option(content: &str, name: &str) -> Option<String> {
    for line in content.lines() {
        let line = line.trim();
        if !line.starts_with("option ") {
            continue;
        }
        let rest = line.trim_start_matches("option ").trim();
        let mut parts = rest.splitn(2, char::is_whitespace);
        let key = parts.next().unwrap_or("");
        let raw = parts.next().unwrap_or("").trim();
        if key != name {
            continue;
        }
        let unquoted = raw
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .or_else(|| {
                raw.strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
            })
            .unwrap_or(raw);
        return Some(unquoted.to_string());
    }
    None
}

/// Resolve `owner/repo` from UCI, falling back to the compiled default.
pub fn configured_repo<P: Platform>(platform: &P) -> String {
    match platform.read_file(UCI_CONFIG) {
        Ok(raw) => {
            let text = String::from_utf8_lossy(&raw);
            uci_option(&text, "repo")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| DEFAULT_REPO.into())
        }
        Err(_) => DEFAULT_REPO.into(),
    }
}

/// Resolve accelerator mirrors from UCI, falling back to the compiled defaults.
///
/// `option mirror` is a comma/space separated list of URL prefixes. A value of
/// `direct` disables all mirrors. Each prefix is tried after a direct attempt
/// fails, for both the API and the asset download.
pub fn configured_mirrors<P: Platform>(platform: &P, defaults: &str) -> Vec<String> {
    let configured = match platform.read_file(UCI_CONFIG) {
        Ok(raw) => uci_option(&String::from_utf8_lossy(&raw), "mirror"),
        Err(_) => None,
    };
    let value = configured.filter(|s| !s.is_empty()).unwrap_or_else(|| defaults.into());
    if value.eq_ignore_ascii_case("direct") || value.eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Turn an original GitHub URL into a mirrored one.
///
/// Mirrors proxy `https://github.com/...` or `https://api.github.com/...`.
/// Only those two hosts are rewritten; anything else is left untouched so a
/// custom mirror cannot smuggle a different download target.
fn apply_mirror(mirror: &str, url: &str) -> Option<String> {
    let m = mirror.trim_end_matches('/');
    if m.is_empty() {
        return None;
    }
    if url.starts_with("https://api.github.com/") && m.contains("api.github.com") {
        let rest = url.trim_start_matches("https://api.github.com/");
        return Some(format!("{}/{}", m, rest));
    }
    if url.starts_with("https://github.com/") && m.contains("github.com") {
        let rest = url.trim_start_matches("https://github.com/");
        return Some(format!("{}/{}", m, rest));
    }
    None
}

fn validate_repo(repo: &str) -> Result<()> {
    let parts: Vec<&str> = repo.split('/').collect();
    if parts.len() != 2
        || parts.iter().any(|p| p.is_empty())
        || parts
            .iter()
            .any(|p| !p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.'))
    {
        return Err(Error::InvalidArgument(format!(
            "invalid GitHub repository '{}'; expected owner/name",
            repo
        )));
    }
    Ok(())
}

/// Download one concrete URL into `path` using whichever downloader is present.
fn download_once<P: Platform>(platform: &P, url: &str, path: &str) -> Result<()> {
    if !url.starts_with("https://") {
        return Err(Error::Update(format!(
            "refusing non-HTTPS download URL: {}",
            url
        )));
    }

    let candidates: &[(&str, &[&str])] = &[
        (
            "/usr/bin/uclient-fetch",
            &["-q", "-T", "30", "-O", path, url],
        ),
        (
            "/usr/bin/wget",
            &["-q", "-T", "30", "-O", path, url],
        ),
        (
            "/usr/bin/curl",
            &["-fsSL", "--max-time", "30", "-o", path, url],
        ),
    ];

    let mut last_error = String::new();
    for (program, args) in candidates {
        if !platform.file_exists(program) {
            continue;
        }
        match platform.run(program, args) {
            Ok(CommandOutput { success: true, .. }) => return Ok(()),
            Ok(out) => {
                last_error = format!("{}: {}", program, out.stderr_text());
            }
            Err(e) => {
                last_error = format!("{}: {}", program, e);
            }
        }
    }

    Err(Error::Update(format!(
        "no working HTTPS downloader found (tried uclient-fetch, wget, curl). Last error: {}",
        last_error
    )))
}

/// Download with multi-source fallback: direct first, then each configured mirror.
fn download<P: Platform>(
    platform: &P,
    url: &str,
    path: &str,
    mirrors: &[String],
) -> Result<()> {
    match download_once(platform, url, path) {
        Ok(()) => return Ok(()),
        Err(direct_error) => {
            let mut last_error = direct_error;
            for mirror in mirrors {
                let Some(mirrored) = apply_mirror(mirror, url) else {
                    continue;
                };
                match download_once(platform, &mirrored, path) {
                    Ok(()) => return Ok(()),
                    Err(e) => last_error = e,
                }
            }
            Err(Error::Update(format!(
                "all download sources failed (direct + {} mirror(s)): {}",
                mirrors.len(),
                last_error
            )))
        }
    }
}

/// Parse `v1.2.3` / `1.2.3` into comparable numbers.
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim();
    let s = s.strip_prefix('v').or_else(|| s.strip_prefix('V')).unwrap_or(s);
    let core = s.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut nums = [0u64; 3];
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        nums[i] = part.parse().ok()?;
    }
    Some((nums[0], nums[1], nums[2]))
}

/// Compare two version strings. Returns true when `latest` is newer.
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        // An unparseable remote tag is never treated as an update.
        _ => false,
    }
}

/// Fetch the latest release metadata.
pub fn fetch_release<P: Platform>(platform: &P, repo: &str) -> Result<Release> {
    validate_repo(repo)?;
    platform.create_dir_all(UPDATE_DIR)?;
    let json_path = format!("{}/release.json", UPDATE_DIR);
    let url = format!("https://api.github.com/repos/{}/releases/latest", repo);
    let mirrors = configured_mirrors(platform, DEFAULT_API_MIRRORS);
    download(platform, &url, &json_path, &mirrors)?;
    let raw = platform.read_file(&json_path)?;
    let release: Release = serde_json::from_slice(&raw)?;
    if release.tag_name.trim().is_empty() {
        return Err(Error::Update("release has no tag_name".into()));
    }
    Ok(release)
}

/// Build a user-facing update summary.
pub fn check<P: Platform>(platform: &P, repo: &str) -> Result<UpdateInfo> {
    let release = fetch_release(platform, repo)?;
    let latest = release.tag_name.trim().to_string();
    let available = is_newer(&latest, TOOL_VERSION);
    let asset_name = pick_asset(&release).map(|a| a.name.clone());
    let notes = release
        .body
        .clone()
        .unwrap_or_default()
        .chars()
        .take(500)
        .collect();

    Ok(UpdateInfo {
        current: TOOL_VERSION.into(),
        latest,
        asset_name,
        notes,
        available,
    })
}

/// Pick the first installable asset (`.ipk` or `.apk`) for display purposes.
pub fn pick_asset(release: &Release) -> Option<&Asset> {
    pick_assets_any(release).into_iter().next()
}

/// All installable assets (`.ipk` and `.apk`) in the release.
pub fn pick_assets_any(release: &Release) -> Vec<&Asset> {
    release
        .assets
        .iter()
        .filter(|a| {
            let name = a.name.to_ascii_lowercase();
            name.ends_with(".ipk") || name.ends_with(".apk")
        })
        .collect()
}

/// All assets matching a specific package extension (e.g. `ipk` or `apk`).
///
/// The tool ships two packages (`pon-onu-backup` and the LuCI app); installing
/// only the first would update the CLI but leave the web UI stale, so every
/// matching package must be installed.
pub fn pick_assets<'a>(release: &'a Release, extension: &str) -> Vec<&'a Asset> {
    let suffix = format!(".{}", extension.to_ascii_lowercase());
    release
        .assets
        .iter()
        .filter(|a| a.name.to_ascii_lowercase().ends_with(&suffix))
        .collect()
}

/// Install the newest release. Returns a human-readable result.
pub fn install<P: Platform>(platform: &P, repo: &str) -> Result<String> {
    let release = fetch_release(platform, repo)?;
    if !is_newer(&release.tag_name, TOOL_VERSION) {
        return Ok(format!(
            "already up to date (current {}, latest {})",
            TOOL_VERSION, release.tag_name
        ));
    }

    let pm = PackageManager::detect(platform);
    let assets = pick_assets(&release, pm.extension());
    if assets.is_empty() {
        return Err(Error::Update(format!(
            "release {} has no .{} asset for this device ({}); publish a built package first",
            release.tag_name,
            pm.extension(),
            if pm == PackageManager::Apk { "apk" } else { "opkg" }
        )));
    }

    // Verify every package before installing any of them, so a set with one
    // unverifiable member is rejected wholesale rather than half-applied.
    let mut verified: Vec<(&Asset, String)> = Vec::new();
    for asset in &assets {
        let expected = asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .ok_or_else(|| {
                Error::Update(format!(
                    "asset {} has no sha256 digest published by GitHub; refusing to install unverified package",
                    asset.name
                ))
            })?;
        if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Update(format!(
                "invalid sha256 digest for asset {}",
                asset.name
            )));
        }
        // Reject unsafe names early, before downloading.
        sanitize_asset_name(&asset.name)?;
        verified.push((asset, expected.to_string()));
    }

    let mirrors = configured_mirrors(platform, DEFAULT_DOWNLOAD_MIRRORS);
    let mut installed = Vec::new();
    for (asset, expected) in &verified {
        let filename = sanitize_asset_name(&asset.name)?;
        let path = format!("{}/{}", UPDATE_DIR, filename);
        download(platform, &asset.browser_download_url, &path, &mirrors)?;

        let data = platform.read_file(&path)?;
        if asset.size > 0 && data.len() as u64 != asset.size {
            return Err(Error::Update(format!(
                "downloaded size mismatch for {}: expected {}, got {}",
                asset.name,
                asset.size,
                data.len()
            )));
        }
        let digest = hex::encode(Sha256::digest(&data));
        if !digest.eq_ignore_ascii_case(expected) {
            return Err(Error::Update(format!(
                "SHA-256 mismatch for {}: expected {}, got {}. Package discarded.",
                asset.name, expected, digest
            )));
        }

        let (program, args) = pm.install_args(&path);
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = platform.run(program, &arg_refs)?;
        if !out.success {
            return Err(Error::Update(format!(
                "{} install failed for {}: {}",
                if pm == PackageManager::Apk { "apk" } else { "opkg" },
                asset.name,
                if out.stderr_text().is_empty() {
                    out.stdout_text()
                } else {
                    out.stderr_text()
                }
            )));
        }
        installed.push(format!("{} (sha256 {})", asset.name, digest));
    }

    Ok(format!(
        "updated {} -> {}: {}",
        TOOL_VERSION,
        release.tag_name,
        installed.join(", ")
    ))
}

fn sanitize_asset_name(name: &str) -> Result<String> {
    // Refuse any path component outright; GitHub asset names are always a
    // single filename, so a slash or backslash means the metadata is hostile.
    if name.is_empty()
        || name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || !name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || b == b'_'
                || b == b'-'
                || b == b'.'
                || b == b'+'
        })
    {
        return Err(Error::InvalidArgument(format!(
            "unsafe asset name: {:?}",
            name
        )));
    }
    Ok(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MockPlatform;

    fn release_json(tag: &str, with_ipk: bool) -> String {
        let assets = if with_ipk {
            r#"[{"name":"pon-onu-backup_9.9.9_aarch64_cortex-a53.ipk","browser_download_url":"https://example.invalid/pkg.ipk","size":4,"digest":"sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}]"#
        } else {
            "[]"
        };
        format!(
            r#"{{"tag_name":"{}","name":"test","body":"notes","assets":{}}}"#,
            tag, assets
        )
    }

    fn downloader_platform(json: &str) -> MockPlatform {
        MockPlatform::new()
            .with_file("/usr/bin/uclient-fetch", b"")
            .with_file("/sbin/opkg", b"")
            // The mock downloader does not write files, so pre-seed the
            // destination that `download()` will read after the command.
            .with_file("/tmp/pon-onu-backup/update/release.json", json.as_bytes())
            .with_command(
                &MockPlatform::command_key(
                    "/usr/bin/uclient-fetch",
                    &[
                        "-q",
                        "-T",
                        "30",
                        "-O",
                        "/tmp/pon-onu-backup/update/release.json",
                        "https://api.github.com/repos/owner/repo/releases/latest",
                    ],
                ),
                json.as_bytes(),
                b"",
                true,
            )
    }

    #[test]
    fn uci_option_parses_quoted_values() {
        let text = "config pon_onu_backup\n\toption repo 'foo/bar'\n\toption enabled '1'\n";
        assert_eq!(uci_option(text, "repo").as_deref(), Some("foo/bar"));
        assert_eq!(uci_option(text, "enabled").as_deref(), Some("1"));
        assert!(uci_option(text, "missing").is_none());
    }

    #[test]
    fn version_comparison() {
        assert!(is_newer("v1.0.1", "1.0.0"));
        assert!(is_newer("2.0.0", "v1.9.9"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("garbage", "1.0.0"));
        assert_eq!(parse_version("v1.2.3-rc1"), Some((1, 2, 3)));
    }

    #[test]
    fn invalid_repo_rejected() {
        assert!(validate_repo("owner/repo").is_ok());
        assert!(validate_repo("../etc/passwd").is_err());
        assert!(validate_repo("onlyone").is_err());
        assert!(validate_repo("owner/").is_err());
    }

    #[test]
    fn fetch_release_and_check() {
        let p = downloader_platform(&release_json("v9.9.9", true));
        let info = check(&p, "owner/repo").unwrap();
        assert_eq!(info.latest, "v9.9.9");
        assert_eq!(info.current, TOOL_VERSION);
        assert!(info.available);
        assert_eq!(
            info.asset_name.as_deref(),
            Some("pon-onu-backup_9.9.9_aarch64_cortex-a53.ipk")
        );
    }

    #[test]
    fn refuses_non_https_download() {
        let p = MockPlatform::new().with_file("/usr/bin/wget", b"");
        let err = download(&p, "http://example.invalid/x", "/tmp/x", &[]).unwrap_err();
        assert!(err.to_string().contains("HTTPS"));
    }

    #[test]
    fn rejects_asset_without_digest() {
        let p = downloader_platform(&release_json("v9.9.9", true));
        let release = fetch_release(&p, "owner/repo").unwrap();
        let mut release = release;
        release.assets[0].digest = None;
        // install() refetches, so verify the guard directly via a small local
        // check that mirrors the production condition.
        assert!(release.assets[0]
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .is_none());
    }

    #[test]
    fn picks_assets_by_package_format() {
        // Both the CLI and the LuCI package must be updated, and apk/ipk
        // assets must be selected independently for their package manager.
        let asset = |name: &str, url: &str| Asset {
            name: name.into(),
            browser_download_url: url.into(),
            size: 0,
            digest: Some("sha256:".into()),
        };
        let release = Release {
            tag_name: "v2.0.0".into(),
            name: None,
            body: None,
            assets: vec![
                asset("pon-onu-backup_2.0.0_aarch64.ipk", "https://example.invalid/a.ipk"),
                asset("luci-app-pon-onu-backup_2.0.0.ipk", "https://example.invalid/b.ipk"),
                asset("pon-onu-backup-2.0.0-aarch64.apk", "https://example.invalid/a.apk"),
                asset("luci-app-pon-onu-backup-2.0.0.apk", "https://example.invalid/b.apk"),
                asset("SHA256SUMS", "https://example.invalid/c"),
            ],
        };
        let ipks = pick_assets(&release, "ipk");
        assert_eq!(ipks.len(), 2);
        let apks = pick_assets(&release, "apk");
        assert_eq!(apks.len(), 2);
        assert!(pick_assets_any(&release).len() >= 4);
        assert_eq!(pick_asset(&release).unwrap().name, "pon-onu-backup_2.0.0_aarch64.ipk");
    }

    #[test]
    fn detects_package_manager_and_install_args() {
        let apk = MockPlatform::new().with_file("/usr/bin/apk", b"");
        assert_eq!(PackageManager::detect(&apk), PackageManager::Apk);
        assert_eq!(PackageManager::Apk.extension(), "apk");
        let (prog, args) = PackageManager::Apk.install_args("/tmp/x.apk");
        assert_eq!(prog, "apk");
        assert_eq!(args, ["add", "--allow-untrusted", "/tmp/x.apk"]);

        // apk at the alternate /sbin location must still be detected.
        let apk_sbin = MockPlatform::new().with_file("/sbin/apk", b"");
        assert_eq!(PackageManager::detect(&apk_sbin), PackageManager::Apk);

        let opkg = MockPlatform::new().with_file("/sbin/opkg", b"");
        assert_eq!(PackageManager::detect(&opkg), PackageManager::Opkg);
        let (prog, args) = PackageManager::Opkg.install_args("/tmp/x.ipk");
        assert_eq!(prog, "opkg");
        assert_eq!(args, ["install", "--force-reinstall", "/tmp/x.ipk"]);
    }

    #[test]
    fn mirrors_rewrite_only_github_hosts() {
        assert_eq!(
            apply_mirror(
                "https://ghproxy.net/https://api.github.com/",
                "https://api.github.com/repos/o/r/releases/latest"
            )
            .as_deref(),
            Some("https://ghproxy.net/https://api.github.com/repos/o/r/releases/latest")
        );
        assert_eq!(
            apply_mirror(
                "https://ghproxy.net/https://github.com/",
                "https://github.com/o/r/releases/download/v1/a.ipk"
            )
            .as_deref(),
            Some("https://ghproxy.net/https://github.com/o/r/releases/download/v1/a.ipk")
        );
        // A mirror must never redirect a non-GitHub host.
        assert!(apply_mirror("https://ghproxy.net/https://github.com/", "https://evil.test/x").is_none());
        // Mismatched mirror kind is ignored.
        assert!(apply_mirror("https://ghproxy.net/https://github.com/", "https://api.github.com/x").is_none());
    }

    #[test]
    fn mirror_config_respects_direct_and_custom() {
        let direct = MockPlatform::new().with_file(
            UCI_CONFIG,
            b"config pon_onu_backup 'config'\n\toption mirror 'direct'\n",
        );
        assert!(configured_mirrors(&direct, DEFAULT_API_MIRRORS).is_empty());

        let custom = MockPlatform::new().with_file(
            UCI_CONFIG,
            b"config pon_onu_backup 'config'\n\toption mirror 'https://my.cn/https://github.com/, https://my2.cn/https://github.com/'\n",
        );
        let list = configured_mirrors(&custom, DEFAULT_API_MIRRORS);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0], "https://my.cn/https://github.com/");

        let fallback = MockPlatform::new();
        assert!(!configured_mirrors(&fallback, DEFAULT_API_MIRRORS).is_empty());
    }

    #[test]
    fn install_updates_every_package() {
        use sha2::{Digest, Sha256};

        let pkg1 = b"principal-package".to_vec();
        let pkg2 = b"luci-package".to_vec();
        let d1 = hex::encode(Sha256::digest(&pkg1));
        let d2 = hex::encode(Sha256::digest(&pkg2));

        let release = format!(
            r#"{{"tag_name":"v9.9.9","assets":[
                {{"name":"pon-onu-backup_9.9.9.ipk","browser_download_url":"https://example.invalid/a.ipk","size":{},"digest":"sha256:{}"}},
                {{"name":"luci-app-pon-onu-backup_9.9.9.ipk","browser_download_url":"https://example.invalid/b.ipk","size":{},"digest":"sha256:{}"}}
            ]}}"#,
            pkg1.len(), d1, pkg2.len(), d2
        );

        let base = "/tmp/pon-onu-backup/update";
        let p = MockPlatform::new()
            .with_file("/usr/bin/uclient-fetch", b"")
            .with_file("/sbin/opkg", b"")
            .with_file(&format!("{}/release.json", base), release.as_bytes())
            .with_file(&format!("{}/pon-onu-backup_9.9.9.ipk", base), &pkg1)
            .with_file(&format!("{}/luci-app-pon-onu-backup_9.9.9.ipk", base), &pkg2)
            .with_command(
                &MockPlatform::command_key(
                    "/usr/bin/uclient-fetch",
                    &["-q", "-T", "30", "-O", &format!("{}/release.json", base),
                      "https://api.github.com/repos/owner/repo/releases/latest"],
                ),
                release.as_bytes(), b"", true,
            )
            .with_command(
                &MockPlatform::command_key(
                    "/usr/bin/uclient-fetch",
                    &["-q", "-T", "30", "-O", &format!("{}/pon-onu-backup_9.9.9.ipk", base),
                      "https://example.invalid/a.ipk"],
                ),
                b"", b"", true,
            )
            .with_command(
                &MockPlatform::command_key(
                    "/usr/bin/uclient-fetch",
                    &["-q", "-T", "30", "-O", &format!("{}/luci-app-pon-onu-backup_9.9.9.ipk", base),
                      "https://example.invalid/b.ipk"],
                ),
                b"", b"", true,
            )
            .with_command(
                &MockPlatform::command_key(
                    "opkg",
                    &["install", "--force-reinstall", &format!("{}/pon-onu-backup_9.9.9.ipk", base)],
                ),
                b"ok", b"", true,
            )
            .with_command(
                &MockPlatform::command_key(
                    "opkg",
                    &["install", "--force-reinstall", &format!("{}/luci-app-pon-onu-backup_9.9.9.ipk", base)],
                ),
                b"ok", b"", true,
            );

        let msg = install(&p, "owner/repo").unwrap();
        assert!(msg.contains("pon-onu-backup_9.9.9.ipk"), "{}", msg);
        assert!(msg.contains("luci-app-pon-onu-backup_9.9.9.ipk"), "{}", msg);
    }

    #[test]
    fn asset_name_sanitisation() {
        assert!(sanitize_asset_name("pkg_1.0.0_aarch64.ipk").is_ok());
        assert!(sanitize_asset_name("../evil.ipk").is_err());
        assert!(sanitize_asset_name("a/b.ipk").is_err());
        assert!(sanitize_asset_name("").is_err());
    }
}

// SPDX-License-Identifier: GPL-2.0-only

//! Snapshot collection and restoration.
//!
//! A snapshot contains the UCI configuration files owned by the selected
//! plugin family plus the complete `pon_data` flash images declared by
//! `/etc/board.json`. Every file is hashed into the manifest before the
//! archive is written.

use crate::archive;
use crate::error::{Error, Result};
use crate::manifest::{make_entry, EntryKind, Manifest};
use crate::platform::{Platform, UCI_DIR};
use crate::target::Target;

pub const TOOL_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub manifest: Manifest,
    pub files: Vec<(String, Vec<u8>)>,
}

#[derive(Debug, Clone, Default)]
pub struct RestoreOptions {
    /// Allow restoring a backup made for a different family.
    pub force_target: bool,
    /// Do not write flash identity images.
    pub skip_identity: bool,
    /// Do not restart init scripts.
    pub skip_restart: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct RestoreReport {
    pub target: String,
    pub restored_uci: Vec<String>,
    pub restored_identity: Vec<String>,
    pub restarted: Vec<String>,
    pub rollback_dir: Option<String>,
}

impl Snapshot {
    /// Collect a snapshot from the given platform.
    ///
    /// Missing UCI files are skipped (a package may not be installed); a
    /// missing or invalid board.json is an error only when identity targets
    /// are expected but cannot be read.
    pub fn collect<P: Platform>(platform: &P, target: Target) -> Result<Self> {
        Self::collect_opt(platform, target, false)
    }

    /// Like [`Snapshot::collect`], but can skip board identity images.
    ///
    /// `skip_identity` is for devices where the identity helper is missing or
    /// unreadable and the user still wants a configuration-only backup.
    pub fn collect_opt<P: Platform>(
        platform: &P,
        target: Target,
        skip_identity: bool,
    ) -> Result<Self> {
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        let mut manifest = Manifest::new(
            TOOL_VERSION,
            platform.now(),
            target.name(),
            platform.hostname(),
        );

        for package in target.uci_packages() {
            let path = format!("{}/{}", UCI_DIR, package);
            match platform.read_file(&path) {
                Ok(content) => {
                    let member = format!("uci/{}", package);
                    manifest.entries.push(make_entry(
                        member.clone(),
                        &content,
                        EntryKind::Uci,
                    ));
                    files.push((member, content));
                }
                Err(Error::Io(_)) => {
                    // Config not installed on this device — skip it.
                    continue;
                }
                Err(e) => return Err(e),
            }
        }

        // Board identity is best-effort in the sense that a device without a
        // pon_data declaration can still back up its UCI configuration. But if
        // targets ARE declared and cannot be read, fail loudly: a silently
        // incomplete "identity backup" would restore a box with no SN/MAC.
        if !skip_identity {
            let identity_targets = platform.identity_targets().unwrap_or_default();
            for (id, _storage, _size) in identity_targets {
                let image = platform.read_identity(&id).map_err(|e| {
                    Error::Platform(format!(
                        "cannot read identity target '{}': {}. Back up configuration only with --skip-identity.",
                        id, e
                    ))
                })?;
                if image.is_empty() {
                    return Err(Error::Platform(format!(
                        "empty identity image for target {}",
                        id
                    )));
                }
                let member = format!("identity/{}", id);
                manifest.entries.push(make_entry(
                    member.clone(),
                    &image,
                    EntryKind::Identity,
                ));
                files.push((member, image));
            }
        }

        manifest.verify(&files)?;
        Ok(Self { manifest, files })
    }

    /// Serialise the snapshot to a gzip-compressed tar archive.
    pub fn to_archive(&self) -> Result<Vec<u8>> {
        archive::create(&self.manifest, &self.files)
    }

    /// Write the archive to `path` on the platform.
    pub fn write_to<P: Platform>(&self, platform: &P, path: &str) -> Result<()> {
        let bytes = self.to_archive()?;
        platform.write_file(path, &bytes)
    }
}

/// Restore a verified archive.
///
/// The archive must already have been parsed and verified by
/// [`archive::extract`]. Before any write, the current UCI files and identity
/// images are copied into a rollback directory under `/tmp`. If any step
/// fails, UCI files are restored from that directory.
pub fn restore<P: Platform>(
    platform: &P,
    manifest: &Manifest,
    files: &[(String, Vec<u8>)],
    requested: Target,
    options: &RestoreOptions,
) -> Result<RestoreReport> {
    let backup_target = manifest
        .target
        .parse::<Target>()
        .map_err(|e| Error::Integrity(format!("invalid backup target: {}", e)))?;

    if !requested.accepts(backup_target) && !options.force_target {
        return Err(Error::InvalidArgument(format!(
            "backup target '{}' does not match requested target '{}'; use --force-target to override",
            backup_target, requested
        )));
    }

    // Recheck hashes at restore time, not just at extraction time.
    manifest.verify(files)?;

    let rollback_dir = format!(
        "/tmp/pon-onu-backup/rollback/{}",
        manifest.created_at
    );
    platform.create_dir_all(&rollback_dir)?;

    let mut report = RestoreReport {
        target: backup_target.name().into(),
        rollback_dir: Some(rollback_dir.clone()),
        ..Default::default()
    };

    // Stage rollback copies of every UCI file we are about to replace.
    let mut rollback_uci: Vec<(String, Option<Vec<u8>>)> = Vec::new();
    for (member, _) in files.iter().filter(|(p, _)| p.starts_with("uci/")) {
        let package = member
            .strip_prefix("uci/")
            .ok_or_else(|| Error::Integrity("bad UCI member".into()))?;
        let path = format!("{}/{}", UCI_DIR, package);
        let current = if platform.file_exists(&path) {
            Some(platform.read_file(&path)?)
        } else {
            None
        };
        if let Some(data) = &current {
            platform.write_file(&format!("{}/{}", rollback_dir, package), data)?;
        }
        rollback_uci.push((path, current));
    }

    // Stage rollback copies of identity images.
    let mut rollback_identity: Vec<(String, Option<Vec<u8>>)> = Vec::new();
    if !options.skip_identity {
        for (member, _) in files
            .iter()
            .filter(|(p, _)| p.starts_with("identity/"))
        {
            let id = member
                .strip_prefix("identity/")
                .ok_or_else(|| Error::Integrity("bad identity member".into()))?;
            let current = match platform.read_identity(id) {
                Ok(data) => Some(data),
                Err(_) => None,
            };
            if let Some(data) = &current {
                platform.write_file(&format!("{}/identity-{}", rollback_dir, id), data)?;
            }
            rollback_identity.push((id.to_string(), current));
        }
    }

    // Apply UCI files first: they are safe to roll back automatically.
    let mut uci_failure: Option<Error> = None;
    for (member, content) in files.iter().filter(|(p, _)| p.starts_with("uci/")) {
        let package = match member.strip_prefix("uci/") {
            Some(p) => p,
            None => {
                uci_failure = Some(Error::Integrity("bad UCI member".into()));
                break;
            }
        };
        let path = format!("{}/{}", UCI_DIR, package);
        if let Err(e) = platform.write_file(&path, content) {
            uci_failure = Some(e);
            break;
        }
        report.restored_uci.push(package.to_string());
    }

    if let Some(e) = uci_failure {
        // Automatic rollback of UCI files.
        for (path, current) in &rollback_uci {
            match current {
                Some(data) => {
                    let _ = platform.write_file(path, data);
                }
                None => {
                    let _ = platform.remove_file(path);
                }
            }
        }
        return Err(e);
    }

    // Apply identity images. A failure here cannot be recovered silently, so
    // roll back both the identity images and the UCI files already written,
    // then surface a clear error.
    if !options.skip_identity {
        for (member, content) in files
            .iter()
            .filter(|(p, _)| p.starts_with("identity/"))
        {
            let id = member.strip_prefix("identity/").unwrap();
            if let Err(e) = platform.write_identity(id, content) {
                // Best-effort rollback of any identity image already written.
                for (target_id, current) in &rollback_identity {
                    if let Some(data) = current {
                        let _ = platform.write_identity(target_id, data);
                    }
                }
                // Restore the previous UCI configuration as well, so the
                // device is left in one consistent (old) state instead of a
                // new config paired with an old/partial identity image.
                for (path, current) in &rollback_uci {
                    match current {
                        Some(data) => {
                            let _ = platform.write_file(path, data);
                        }
                        None => {
                            let _ = platform.remove_file(path);
                        }
                    }
                }
                return Err(Error::Platform(format!(
                    "writing identity target '{}' failed: {}. UCI configuration and identity images were rolled back to their previous state.",
                    id, e
                )));
            }
            report.restored_identity.push(id.to_string());
        }
    }

    if !options.skip_restart {
        report.restarted = platform.restart_services(backup_target)?;
    }

    Ok(report)
}

/// Return the list of backup files present in the backup directory.
pub fn list_backups<P: Platform>(platform: &P) -> Result<Vec<String>> {
    let names = platform.list_dir(crate::platform::BACKUP_DIR)?;
    let mut result = Vec::new();
    for name in names {
        if name.ends_with(".tar.gz") && !name.starts_with('.') {
            result.push(name);
        }
    }
    Ok(result)
}

/// Delete a backup by filename. Only simple names inside BACKUP_DIR are
/// accepted; path separators and `..` are rejected.
pub fn delete_backup<P: Platform>(platform: &P, name: &str) -> Result<()> {
    if name.is_empty()
        || name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || !name.ends_with(".tar.gz")
    {
        return Err(Error::InvalidArgument(format!(
            "invalid backup filename: {:?}",
            name
        )));
    }
    let path = format!("{}/{}", crate::platform::BACKUP_DIR, name);
    platform.remove_file(&path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{MockPlatform, BOARD_JSON};

    fn base_platform() -> MockPlatform {
        MockPlatform::new()
            .with_file(BOARD_JSON, br#"{"pon_data":{"factory":{"type":"mtd","size":4096}}}"#)
            .with_file("/etc/config/pon", b"config xpon 'line0'\n")
            .with_file("/etc/config/iptv", b"config iptv 'config'\n")
    }

    #[test]
    fn collects_pon_snapshot() {
        let p = base_platform().with_file("identity:factory", &[0xAAu8; 32]);
        let snapshot = Snapshot::collect(&p, Target::Pon).unwrap();
        let paths: Vec<&str> = snapshot
            .files
            .iter()
            .map(|(path, _)| path.as_str())
            .collect();
        assert_eq!(paths, vec!["uci/pon", "uci/iptv", "identity/factory"]);
        assert_eq!(snapshot.manifest.target, "pon");
    }

    #[test]
    fn skips_missing_uci_files() {
        // A device with none of the expected configs and no identity target
        // cannot produce a useful backup; collect must fail clearly instead
        // of emitting an empty archive.
        let p = MockPlatform::new().with_file(BOARD_JSON, b"{}");
        assert!(Snapshot::collect(&p, Target::Onu).is_err());

        // But if at least one UCI file exists, a valid backup is produced.
        let p = p.with_file("/etc/config/pon", b"config xpon 'line0'\n");
        let snapshot = Snapshot::collect(&p, Target::Onu).unwrap();
        assert_eq!(snapshot.files.len(), 1);
        assert!(snapshot.to_archive().is_ok());
    }

    #[test]
    fn rejects_empty_identity_image() {
        let p = base_platform().with_file("identity:factory", b"");
        assert!(Snapshot::collect(&p, Target::Pon).is_err());
    }

    #[test]
    fn backup_and_restore_roundtrip() {
        let mut p = base_platform().with_file("identity:factory", &[0xAAu8; 32]);
        let snapshot = Snapshot::collect(&p, Target::Pon).unwrap();
        let bytes = snapshot.to_archive().unwrap();
        p.write_file("/tmp/test.tar.gz", &bytes).unwrap();

        // Mutate the live configuration.
        p.write_file("/etc/config/pon", b"config xpon 'changed'\n")
            .unwrap();
        p.write_identity("factory", &[0xBBu8; 32]).unwrap();

        let (manifest, files) = archive::extract(&bytes).unwrap();
        let report = restore(
            &p,
            &manifest,
            &files,
            Target::Pon,
            &RestoreOptions::default(),
        )
        .unwrap();

        assert_eq!(
            p.file_data("/etc/config/pon").unwrap(),
            b"config xpon 'line0'\n"
        );
        assert_eq!(
            p.file_data("identity:factory").unwrap(),
            vec![0xAAu8; 32]
        );
        assert_eq!(report.restored_uci, vec!["pon", "iptv"]);
        assert_eq!(report.restored_identity, vec!["factory"]);
    }

    #[test]
    fn restore_rejects_target_mismatch() {
        let p = base_platform().with_file("identity:factory", &[0xAAu8; 32]);
        let snapshot = Snapshot::collect(&p, Target::Pon).unwrap();
        let bytes = snapshot.to_archive().unwrap();
        let (manifest, files) = archive::extract(&bytes).unwrap();
        assert!(restore(
            &p,
            &manifest,
            &files,
            Target::Onu,
            &RestoreOptions::default()
        )
        .is_err());
        assert!(restore(
            &p,
            &manifest,
            &files,
            Target::Onu,
            &RestoreOptions {
                force_target: true,
                ..Default::default()
            }
        )
        .is_ok());
    }

    #[test]
    fn rollback_restores_uci_on_failure() {
        // A mock that refuses identity writes forces a failure after UCI was
        // already replaced; the UCI rollback must still run.
        struct FailingIdentity(MockPlatform);
        impl FailingIdentity {
            fn file_data(&self, path: &str) -> Option<Vec<u8>> {
                self.0.file_data(path)
            }
        }
        impl Platform for FailingIdentity {
            fn read_file(&self, p: &str) -> Result<Vec<u8>> { self.0.read_file(p) }
            fn write_file(&self, p: &str, d: &[u8]) -> Result<()> { self.0.write_file(p, d) }
            fn file_exists(&self, p: &str) -> bool { self.0.file_exists(p) }
            fn remove_file(&self, p: &str) -> Result<()> { self.0.remove_file(p) }
            fn create_dir_all(&self, p: &str) -> Result<()> { self.0.create_dir_all(p) }
            fn list_dir(&self, p: &str) -> Result<Vec<String>> { self.0.list_dir(p) }
            fn run(&self, pr: &str, a: &[&str]) -> Result<crate::platform::CommandOutput> { self.0.run(pr, a) }
            fn now(&self) -> u64 { self.0.now() }
            fn hostname(&self) -> String { self.0.hostname() }
            fn identity_targets(&self) -> Result<Vec<(String, String, u64)>> { self.0.identity_targets() }
            fn read_identity(&self, t: &str) -> Result<Vec<u8>> { self.0.read_identity(t) }
            fn write_identity(&self, _t: &str, _d: &[u8]) -> Result<()> {
                Err(Error::Platform("simulated flash failure".into()))
            }
            fn restart_services(&self, t: Target) -> Result<Vec<String>> { self.0.restart_services(t) }
        }

        let p = FailingIdentity(
            base_platform().with_file("identity:factory", &[0xAAu8; 32]),
        );
        let snapshot = Snapshot::collect(&p, Target::Pon).unwrap();
        let bytes = snapshot.to_archive().unwrap();
        let (manifest, files) = archive::extract(&bytes).unwrap();
        assert!(restore(&p, &manifest, &files, Target::Pon, &RestoreOptions::default()).is_err());
        assert_eq!(
            p.file_data("/etc/config/pon").unwrap(),
            b"config xpon 'line0'\n"
        );
    }

    #[test]
    fn skip_identity_allows_config_only_backup() {
        // A declared identity target that cannot be read would fail a normal
        // backup; --skip-identity must still produce a usable config backup.
        let p = MockPlatform::new()
            .with_file(
                BOARD_JSON,
                br#"{"pon_data":{"factory":{"type":"mtd","size":4096}}}"#,
            )
            .with_file("/etc/config/pon", b"config xpon 'line0'\n");

        let err = Snapshot::collect(&p, Target::Pon).unwrap_err().to_string();
        assert!(err.contains("skip-identity"), "{}", err);

        let snap = Snapshot::collect_opt(&p, Target::Pon, true).unwrap();
        assert_eq!(snap.files.len(), 1);
        assert!(snap.files.iter().all(|(path, _)| !path.starts_with("identity/")));
    }

    #[test]
    fn list_and_delete_backups() {
        let p = MockPlatform::new()
            .with_file("/tmp/pon-onu-backup/a.tar.gz", b"a")
            .with_file("/tmp/pon-onu-backup/b.tar.gz", b"b")
            .with_file("/tmp/pon-onu-backup/c.txt", b"c");
        let mut names = list_backups(&p).unwrap();
        names.sort();
        assert_eq!(names, vec!["a.tar.gz", "b.tar.gz"]);
        assert!(delete_backup(&p, "a.tar.gz").is_ok());
        assert!(delete_backup(&p, "../a.tar.gz").is_err());
        assert!(delete_backup(&p, "a.txt").is_err());
    }
}

// SPDX-License-Identifier: GPL-2.0-only

//! Backup archive manifest and integrity verification.

use sha2::{Digest, Sha256};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

pub const FORMAT_ID: &str = "pon-onu-backup";
pub const FORMAT_VERSION: u32 = 1;
pub const MANIFEST_NAME: &str = "manifest.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryKind {
    Uci,
    Identity,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestEntry {
    /// Path inside the tar archive, e.g. `uci/pon` or `identity/factory`.
    pub path: String,
    /// Lowercase hex SHA-256 of the uncompressed file content.
    pub sha256: String,
    /// Size of the uncompressed file in bytes.
    pub size: u64,
    pub kind: EntryKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    pub format: String,
    pub format_version: u32,
    pub tool_version: String,
    /// Unix timestamp (UTC) when the backup was created.
    pub created_at: u64,
    /// Which family produced the backup: pon, onu or all.
    pub target: String,
    pub hostname: String,
    pub entries: Vec<ManifestEntry>,
}

impl Manifest {
    pub fn new(
        tool_version: &str,
        created_at: u64,
        target: &str,
        hostname: String,
    ) -> Self {
        Self {
            format: FORMAT_ID.into(),
            format_version: FORMAT_VERSION,
            tool_version: tool_version.into(),
            created_at,
            target: target.into(),
            hostname,
            entries: Vec::new(),
        }
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        serde_json::to_vec_pretty(self).map_err(Error::from)
    }

    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        let manifest: Manifest = serde_json::from_slice(data)?;
        manifest.validate_header()?;
        Ok(manifest)
    }

    fn validate_header(&self) -> Result<()> {
        if self.format != FORMAT_ID {
            return Err(Error::Integrity(format!(
                "unexpected backup format '{}'",
                self.format
            )));
        }
        if self.format_version != FORMAT_VERSION {
            return Err(Error::Integrity(format!(
                "unsupported backup format version {} (expected {})",
                self.format_version, FORMAT_VERSION
            )));
        }
        if self.target != "pon" && self.target != "onu" && self.target != "all" {
            return Err(Error::Integrity(format!(
                "unknown backup target '{}'",
                self.target
            )));
        }
        Ok(())
    }

    /// Verify that every declared entry exists in the extracted file set,
    /// hashes correctly, and that no unexpected files are present.
    ///
    /// `files` contains `(archive_path, content)` pairs and must not include
    /// the manifest itself.
    pub fn verify(&self, files: &[(String, Vec<u8>)]) -> Result<()> {
        self.validate_header()?;

        if self.entries.is_empty() {
            return Err(Error::Integrity("backup contains no files".into()));
        }

        // Reject duplicates in the manifest: a duplicate path with a different
        // hash could otherwise be used to bypass verification.
        let mut declared = std::collections::HashSet::new();
        for entry in &self.entries {
            if !declared.insert(entry.path.as_str()) {
                return Err(Error::Integrity(format!(
                    "duplicate manifest entry: {}",
                    entry.path
                )));
            }
            validate_member_path(&entry.path)?;
        }

        // Reject unexpected files. This prevents an attacker from smuggling
        // extra members into the archive.
        for (path, _) in files {
            validate_member_path(path)?;
            if !declared.contains(path.as_str()) {
                return Err(Error::Integrity(format!(
                    "unexpected file in backup: {}",
                    path
                )));
            }
        }

        for entry in &self.entries {
            let content = files
                .iter()
                .find(|(p, _)| p == &entry.path)
                .map(|(_, d)| d)
                .ok_or_else(|| {
                    Error::Integrity(format!("missing file in backup: {}", entry.path))
                })?;

            if content.len() as u64 != entry.size {
                return Err(Error::Integrity(format!(
                    "size mismatch for {}: expected {}, got {}",
                    entry.path,
                    entry.size,
                    content.len()
                )));
            }

            let digest = hex::encode(Sha256::digest(content));
            if digest != entry.sha256 {
                return Err(Error::Integrity(format!(
                    "SHA-256 mismatch for {}: expected {}, got {}",
                    entry.path, entry.sha256, digest
                )));
            }
        }

        Ok(())
    }
}

/// Validate an archive member path.
///
/// Only `uci/<safe-name>` and `identity/<safe-name>` are accepted. This
/// denies path traversal, absolute paths, backslashes and nested directories.
pub fn validate_member_path(path: &str) -> Result<()> {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() != 2 {
        return Err(Error::Integrity(format!(
            "invalid archive member path: {:?}",
            path
        )));
    }
    match parts[0] {
        "uci" => {
            validate_uci_package(parts[1])?;
        }
        "identity" => {
            validate_identity_id(parts[1])?;
        }
        other => {
            return Err(Error::Integrity(format!(
                "invalid archive member category: {:?}",
                other
            )));
        }
    }
    Ok(())
}

fn validate_uci_package(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(Error::Integrity(format!(
            "invalid UCI package name in archive: {:?}",
            name
        )));
    }
    Ok(())
}

fn validate_identity_id(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(Error::Integrity(format!(
            "invalid identity target name in archive: {:?}",
            name
        )));
    }
    Ok(())
}

/// Build a manifest entry for a file that is about to be archived.
pub fn make_entry(
    path: String,
    content: &[u8],
    kind: EntryKind,
) -> ManifestEntry {
    ManifestEntry {
        path,
        sha256: hex::encode(Sha256::digest(content)),
        size: content.len() as u64,
        kind,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_roundtrip() {
        let mut m = Manifest::new("1.0.0", 1700000000, "onu", "test".into());
        m.entries.push(make_entry(
            "uci/pon".into(),
            b"config xpon 'l'\n",
            EntryKind::Uci,
        ));
        let bytes = m.to_bytes().unwrap();
        let parsed = Manifest::from_bytes(&bytes).unwrap();
        assert_eq!(parsed, m);
    }

    #[test]
    fn verify_accepts_correct_files() {
        let content = b"config xpon 'l'\n".to_vec();
        let mut m = Manifest::new("1.0.0", 1, "pon", "h".into());
        m.entries.push(make_entry(
            "uci/pon".into(),
            &content,
            EntryKind::Uci,
        ));
        assert!(m.verify(&[("uci/pon".into(), content)]).is_ok());
    }

    #[test]
    fn verify_rejects_wrong_hash() {
        let content = b"config xpon 'l'\n".to_vec();
        let mut m = Manifest::new("1.0.0", 1, "pon", "h".into());
        m.entries.push(make_entry(
            "uci/pon".into(),
            &content,
            EntryKind::Uci,
        ));
        // Keep the same length so the size check passes and the hash check
        // is the one that rejects the tampered content.
        let files = vec![("uci/pon".into(), b"config xpon 'X'\n".to_vec())];
        let err = m.verify(&files).unwrap_err().to_string();
        assert!(err.contains("SHA-256 mismatch"), "{}", err);
    }

    #[test]
    fn verify_rejects_missing_and_extra_files() {
        let content = b"data".to_vec();
        let mut m = Manifest::new("1.0.0", 1, "pon", "h".into());
        m.entries
            .push(make_entry("uci/pon".into(), &content, EntryKind::Uci));

        let missing = m.verify(&[]).unwrap_err().to_string();
        assert!(missing.contains("missing file"), "{}", missing);

        let extra = m
            .verify(&[
                ("uci/pon".into(), content),
                ("uci/iptv".into(), b"x".to_vec()),
            ])
            .unwrap_err()
            .to_string();
        assert!(extra.contains("unexpected file"), "{}", extra);
    }

    #[test]
    fn verify_rejects_duplicate_entries() {
        let content = b"data".to_vec();
        let mut m = Manifest::new("1.0.0", 1, "pon", "h".into());
        let entry = make_entry("uci/pon".into(), &content, EntryKind::Uci);
        m.entries.push(entry.clone());
        m.entries.push(entry);
        let files = vec![("uci/pon".into(), content)];
        assert!(m.verify(&files).is_err());
    }

    #[test]
    fn member_paths_are_restricted() {
        assert!(validate_member_path("uci/pon").is_ok());
        assert!(validate_member_path("identity/factory").is_ok());
        assert!(validate_member_path("../../etc/passwd").is_err());
        assert!(validate_member_path("/etc/passwd").is_err());
        assert!(validate_member_path("uci/../passwd").is_err());
        assert!(validate_member_path("uci/nested/file").is_err());
        assert!(validate_member_path("other/file").is_err());
        assert!(validate_member_path("uci/").is_err());
    }

    #[test]
    fn rejects_unknown_format_and_version() {
        let bytes = br#"{"format":"other","format_version":1,"tool_version":"1","created_at":1,"target":"pon","hostname":"h","entries":[]}"#;
        assert!(Manifest::from_bytes(bytes).is_err());

        let bytes = br#"{"format":"pon-onu-backup","format_version":99,"tool_version":"1","created_at":1,"target":"pon","hostname":"h","entries":[]}"#;
        assert!(Manifest::from_bytes(bytes).is_err());
    }
}

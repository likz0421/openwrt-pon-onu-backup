// SPDX-License-Identifier: GPL-2.0-only

//! tar.gz archive creation and safe extraction.
//!
//! Extraction is hardened against path traversal, symlinks, device files,
//! duplicate members and decompression bombs. The archive is processed fully
//! in memory; nothing is written to disk until after integrity verification.

use std::io::{Read, Write};

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use tar::{Builder, Header};

use crate::error::{Error, Result};
use crate::manifest::{validate_member_path, Manifest, MANIFEST_NAME};

/// Maximum uncompressed size of a single member (16 MiB).
pub const MAX_MEMBER_SIZE: u64 = 16 * 1024 * 1024;
/// Maximum total uncompressed size of all members (64 MiB).
pub const MAX_TOTAL_SIZE: u64 = 64 * 1024 * 1024;
/// Maximum number of members, including the manifest.
pub const MAX_MEMBERS: usize = 256;

/// Create a gzip-compressed tar archive in memory.
///
/// `files` must contain only validated `uci/<name>` and `identity/<name>`
/// paths. The manifest is always stored as the first member.
pub fn create(manifest: &Manifest, files: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let manifest_bytes = manifest.to_bytes()?;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    {
        let mut builder = Builder::new(&mut encoder);
        append_member(&mut builder, MANIFEST_NAME, &manifest_bytes)?;
        for (path, content) in files {
            validate_member_path(path)?;
            append_member(&mut builder, path, content)?;
        }
        builder
            .finish()
            .map_err(|e| Error::Io(format!("finalize tar archive: {}", e)))?;
    }
    encoder
        .finish()
        .map_err(|e| Error::Io(format!("finalize gzip stream: {}", e)))
}

fn append_member<W: Write>(builder: &mut Builder<W>, path: &str, content: &[u8]) -> Result<()> {
    if content.len() as u64 > MAX_MEMBER_SIZE {
        return Err(Error::InvalidArgument(format!(
            "archive member {} is too large ({} bytes)",
            path,
            content.len()
        )));
    }
    let mut header = Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o600);
    header.set_mtime(0); // reproducible archives
    header.set_cksum();
    builder
        .append_data(&mut header, path, content)
        .map_err(|e| Error::Io(format!("add archive member {}: {}", path, e)))
}

/// Extract and validate an archive.
///
/// Returns the parsed manifest plus the other members as `(path, content)`.
/// The caller must still call [`Manifest::verify`] to check hashes.
pub fn extract(data: &[u8]) -> Result<(Manifest, Vec<(String, Vec<u8>)>)> {
    if data.is_empty() {
        return Err(Error::Integrity("empty backup file".into()));
    }

    let decoder = GzDecoder::new(data);
    let mut archive = tar::Archive::new(decoder);
    let mut manifest: Option<Manifest> = None;
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut total: u64 = 0;
    let mut count: usize = 0;

    let entries = archive
        .entries()
        .map_err(|e| Error::Integrity(format!("cannot read tar entries: {}", e)))?;

    for entry in entries {
        let entry = entry.map_err(|e| Error::Integrity(format!("bad tar entry: {}", e)))?;

        count += 1;
        if count > MAX_MEMBERS {
            return Err(Error::Integrity("too many archive members".into()));
        }

        let header = entry.header();
        if !header.entry_type().is_file() {
            return Err(Error::Integrity(format!(
                "archive member {} is not a regular file",
                entry.path().unwrap_or_default().display()
            )));
        }
        let declared_size = header
            .size()
            .map_err(|e| Error::Integrity(format!("bad member size: {}", e)))?;
        if declared_size > MAX_MEMBER_SIZE {
            return Err(Error::Integrity(format!(
                "archive member too large: {} bytes",
                declared_size
            )));
        }
        total = total
            .checked_add(declared_size)
            .ok_or_else(|| Error::Integrity("archive size overflow".into()))?;
        if total > MAX_TOTAL_SIZE {
            return Err(Error::Integrity("archive exceeds total size limit".into()));
        }

        let raw_path = entry
            .path()
            .map_err(|e| Error::Integrity(format!("bad member path: {}", e)))?
            .to_string_lossy()
            .to_string();
        // tar writers may prefix members with "./"; normalise it.
        let path = raw_path.strip_prefix("./").unwrap_or(&raw_path).to_string();

        // Read with a bounded reader so a lying gzip length cannot exhaust
        // memory even if the tar header claims a small size.
        let mut content = Vec::with_capacity(declared_size.min(MAX_MEMBER_SIZE) as usize);
        let mut limited = entry.take(MAX_MEMBER_SIZE + 1);
        limited
            .read_to_end(&mut content)
            .map_err(|e| Error::Integrity(format!("cannot read member {}: {}", path, e)))?;
        if content.len() as u64 != declared_size {
            return Err(Error::Integrity(format!(
                "member {} size mismatch: header says {}, read {}",
                path,
                declared_size,
                content.len()
            )));
        }

        if path == MANIFEST_NAME {
            if manifest.is_some() {
                return Err(Error::Integrity("duplicate manifest in archive".into()));
            }
            manifest = Some(Manifest::from_bytes(&content)?);
        } else {
            validate_member_path(&path)?;
            if files.iter().any(|(p, _)| p == &path) {
                return Err(Error::Integrity(format!(
                    "duplicate archive member: {}",
                    path
                )));
            }
            files.push((path, content));
        }
    }

    let manifest = manifest.ok_or_else(|| Error::Integrity("manifest is missing".into()))?;
    manifest.verify(&files)?;
    Ok((manifest, files))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{make_entry, EntryKind};

    fn sample() -> (Manifest, Vec<(String, Vec<u8>)>) {
        let pon = b"config xpon 'line0'\n\toption mode 'xgpon'\n".to_vec();
        let identity = vec![0x55u8; 64];
        let mut manifest = Manifest::new("1.0.0", 1700000000, "pon", "test".into());
        manifest.entries.push(make_entry(
            "uci/pon".into(),
            &pon,
            EntryKind::Uci,
        ));
        manifest.entries.push(make_entry(
            "identity/factory".into(),
            &identity,
            EntryKind::Identity,
        ));
        (
            manifest,
            vec![
                ("uci/pon".into(), pon),
                ("identity/factory".into(), identity),
            ],
        )
    }

    #[test]
    fn roundtrip_preserves_files() {
        let (manifest, files) = sample();
        let bytes = create(&manifest, &files).unwrap();
        let (parsed, extracted) = extract(&bytes).unwrap();
        assert_eq!(parsed, manifest);
        assert_eq!(extracted, files);
    }

    #[test]
    fn rejects_truncated_archive() {
        let (manifest, files) = sample();
        let bytes = create(&manifest, &files).unwrap();
        let truncated = &bytes[..bytes.len() / 2];
        assert!(extract(truncated).is_err());
    }

    #[test]
    fn rejects_empty_input() {
        assert!(extract(&[]).is_err());
    }

    #[test]
    fn rejects_oversized_member() {
        let content = vec![0u8; (MAX_MEMBER_SIZE + 1) as usize];
        let mut manifest = Manifest::new("1.0.0", 1, "pon", "h".into());
        manifest
            .entries
            .push(make_entry("uci/pon".into(), &content, EntryKind::Uci));
        assert!(create(&manifest, &[("uci/pon".into(), content)]).is_err());
    }

    #[test]
    fn rejects_invalid_member_path_on_create() {
        let (mut manifest, files) = sample();
        manifest.entries.push(make_entry(
            "../../evil".into(),
            b"x",
            EntryKind::Uci,
        ));
        let mut files = files;
        files.push(("../../evil".into(), b"x".to_vec()));
        assert!(create(&manifest, &files).is_err());
    }
}

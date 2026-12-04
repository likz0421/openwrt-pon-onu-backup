// SPDX-License-Identifier: GPL-2.0-only

//! Platform abstraction.
//!
//! All OS interaction goes through the [`Platform`] trait. The real
//! implementation targets OpenWrt; tests inject a memory-backed mock so the
//! backup/restore/update logic can be verified on a build host.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::error::{Error, Result};
use crate::target::Target;

/// Result of running an external program.
#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub success: bool,
    pub code: Option<i32>,
}

impl CommandOutput {
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_string()
    }

    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim().to_string()
    }
}

/// Everything the tool needs from the underlying system.
pub trait Platform {
    fn read_file(&self, path: &str) -> Result<Vec<u8>>;
    fn write_file(&self, path: &str, data: &[u8]) -> Result<()>;
    fn file_exists(&self, path: &str) -> bool;
    fn remove_file(&self, path: &str) -> Result<()>;
    fn create_dir_all(&self, path: &str) -> Result<()>;
    fn list_dir(&self, path: &str) -> Result<Vec<String>>;
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput>;
    fn now(&self) -> u64;
    fn hostname(&self) -> String;

    /// pon_data targets declared by board.json: (id, type, size).
    fn identity_targets(&self) -> Result<Vec<(String, String, u64)>>;
    fn read_identity(&self, target: &str) -> Result<Vec<u8>>;
    fn write_identity(&self, target: &str, image: &[u8]) -> Result<()>;
    fn restart_services(&self, target: Target) -> Result<Vec<String>>;
}

// ---------------------------------------------------------------------------
// OpenWrt implementation
// ---------------------------------------------------------------------------

pub const UCI_DIR: &str = "/etc/config";
pub const BACKUP_DIR: &str = "/tmp/pon-onu-backup";
pub const BOARD_JSON: &str = "/etc/board.json";
pub const PON_DATA_HELPER: &str = "/usr/libexec/airoha-pon-data";
/// Self-contained reader shipped by this package. The upstream
/// `airoha-pon-data read` exists only in the naoki66 ONU package; the pbs05
/// PON package has no read verb, so backup uses this helper on both families.
pub const PON_DATA_READ_HELPER: &str = "/usr/libexec/pon-onu-backup-identity";
pub const PON_DATA_READ_OUT: &str = "/tmp/pon-board-backup.bin";
pub const PON_DATA_WRITE_IN: &str = "/tmp/pon-board-data.bin";
pub const PON_DATA_LOCK: &str = "/tmp/airoha-pon-data.lock";

#[derive(Debug, Clone)]
pub struct OpenWrtPlatform {
    /// Optional path prefix, used only by integration tests to redirect all
    /// filesystem access into a temporary root. Empty in production.
    root: String,
}

impl OpenWrtPlatform {
    pub fn new() -> Self {
        Self { root: String::new() }
    }

    /// Build a platform rooted at `prefix` (for tests/simulation).
    pub fn with_root(prefix: &str) -> Self {
        Self {
            root: prefix.trim_end_matches('/').to_string(),
        }
    }

    fn path(&self, absolute: &str) -> String {
        if self.root.is_empty() {
            absolute.to_string()
        } else {
            format!("{}{}", self.root, absolute)
        }
    }

    /// Acquire the same lock directory used by pon-board-identity so two
    /// writers never race on the fixed `/tmp/pon-board-*.bin` paths.
    pub fn acquire_data_lock(&self) -> Result<DataLock> {
        let lock = self.path(PON_DATA_LOCK);
        // The lock lives in /tmp; make sure it exists before create_dir, which
        // fails with ENOENT (not AlreadyExists) when the parent is missing.
        if let Some(parent) = Path::new(&lock).parent() {
            let _ = fs::create_dir_all(parent);
        }
        for _ in 0..50 {
            match fs::create_dir(&lock) {
                Ok(()) => return Ok(DataLock { path: lock }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(e) => return Err(Error::Io(format!("cannot create data lock: {}", e))),
            }
        }
        Err(Error::Platform(
            "board data is busy (lock held by another process)".into(),
        ))
    }

    /// Resolve pon_data targets from `/etc/board.json`.
    /// Returns `(id, type, size)` tuples.
    pub fn identity_targets(&self) -> Result<Vec<(String, String, u64)>> {
        let raw = self.read_file(BOARD_JSON)?;
        parse_identity_targets(&raw)
    }

    /// Read one flash image through our self-contained helper.
    ///
    /// Uses `pon-onu-backup-identity` (shipped with this package) rather than
    /// `airoha-pon-data read`, because the pbs05 PON helper has no read verb.
    /// Both helpers implement identical NAND/UBI locate+read logic.
    pub fn read_identity(&self, target: &str) -> Result<Vec<u8>> {
        let _lock = self.acquire_data_lock()?;
        let out_path = self.path(PON_DATA_READ_OUT);
        // Remove a stale image so a failed read can never be mistaken for a
        // successful one by reading last run's file.
        let _ = fs::remove_file(&out_path);
        let out = self.run(PON_DATA_READ_HELPER, &[target, &out_path])?;
        if !out.success {
            return Err(Error::Command {
                program: PON_DATA_READ_HELPER.into(),
                detail: if out.stderr_text().is_empty() {
                    out.stdout_text()
                } else {
                    out.stderr_text()
                },
            });
        }
        self.read_file(PON_DATA_READ_OUT)
    }

    /// Write one flash image through the upstream helper.
    pub fn write_identity(&self, target: &str, image: &[u8]) -> Result<()> {
        if image.is_empty() {
            return Err(Error::InvalidArgument("empty identity image".into()));
        }
        let _lock = self.acquire_data_lock()?;
        self.write_file(PON_DATA_WRITE_IN, image)?;
        let out = self.run(PON_DATA_HELPER, &["write", target])?;
        if !out.success {
            return Err(Error::Command {
                program: PON_DATA_HELPER.into(),
                detail: if out.stderr_text().is_empty() {
                    out.stdout_text()
                } else {
                    out.stderr_text()
                },
            });
        }
        Ok(())
    }

    /// Restart the init scripts owned by the selected families.
    /// Missing scripts are skipped; a failing restart is reported but does not
    /// undo an already restored configuration.
    pub fn restart_services(&self, target: Target) -> Result<Vec<String>> {
        let mut scripts = vec![
            "/etc/init.d/pon",
            "/etc/init.d/airoha-pond",
            "/etc/init.d/airoha-pon-debug",
        ];
        match target {
            Target::Pon => scripts.push("/etc/init.d/iptv"),
            Target::Onu => scripts.extend([
                "/etc/init.d/internet",
                "/etc/init.d/iptv",
                "/etc/init.d/voice",
            ]),
            Target::All => scripts.extend([
                "/etc/init.d/internet",
                "/etc/init.d/iptv",
                "/etc/init.d/voice",
            ]),
        }

        let mut restarted = Vec::new();
        for script in scripts {
            if !self.file_exists(script) {
                continue;
            }
            let out = self.run(script, &["restart"])?;
            if !out.success {
                return Err(Error::Command {
                    program: script.into(),
                    detail: out.stderr_text(),
                });
            }
            restarted.push(script.to_string());
        }
        Ok(restarted)
    }
}

impl Platform for OpenWrtPlatform {
    fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        let path = self.path(path);
        fs::read(&path).map_err(|e| Error::Io(format!("read {}: {}", path, e)))
    }

    fn write_file(&self, path: &str, data: &[u8]) -> Result<()> {
        let path = self.path(path);
        if let Some(parent) = Path::new(&path).parent() {
            fs::create_dir_all(parent)
                .map_err(|e| Error::Io(format!("create {}: {}", parent.display(), e)))?;
        }
        fs::write(&path, data).map_err(|e| Error::Io(format!("write {}: {}", path, e)))
    }

    fn file_exists(&self, path: &str) -> bool {
        Path::new(&self.path(path)).exists()
    }

    fn remove_file(&self, path: &str) -> Result<()> {
        let path = self.path(path);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::Io(format!("remove {}: {}", path, e))),
        }
    }

    fn create_dir_all(&self, path: &str) -> Result<()> {
        let path = self.path(path);
        fs::create_dir_all(&path).map_err(|e| Error::Io(format!("mkdir {}: {}", path, e)))
    }

    fn list_dir(&self, path: &str) -> Result<Vec<String>> {
        let path = self.path(path);
        let entries = match fs::read_dir(&path) {
            Ok(entries) => entries,
            // A missing backup directory simply means "no backups yet". This
            // must not fail: the LuCI page lists backups on load, and erroring
            // here would block the whole page on a freshly installed system.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::Io(format!("list {}: {}", path, e))),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| Error::Io(e.to_string()))?;
            if let Some(name) = entry.file_name().to_str() {
                names.push(name.to_string());
            }
        }
        names.sort();
        Ok(names)
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput> {
        // No shell is involved: arguments are passed verbatim, so a malicious
        // backup file can never inject commands through filenames.
        // In prefixed (test) mode, absolute program paths are redirected into
        // the test root too, keeping file access and command execution isolated.
        let resolved = if program.starts_with('/') {
            self.path(program)
        } else {
            program.to_string()
        };
        let output = Command::new(&resolved)
            .args(args)
            .output()
            .map_err(|e| Error::Command {
                program: program.into(),
                detail: e.to_string(),
            })?;
        Ok(CommandOutput {
            stdout: output.stdout,
            stderr: output.stderr,
            success: output.status.success(),
            code: output.status.code(),
        })
    }

    fn now(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    fn hostname(&self) -> String {
        let out = self.run("/bin/cat", &["/proc/sys/kernel/hostname"]).ok();
        out.map(|o| o.stdout_text())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "openwrt".into())
    }

    fn identity_targets(&self) -> Result<Vec<(String, String, u64)>> {
        OpenWrtPlatform::identity_targets(self)
    }

    fn read_identity(&self, target: &str) -> Result<Vec<u8>> {
        OpenWrtPlatform::read_identity(self, target)
    }

    fn write_identity(&self, target: &str, image: &[u8]) -> Result<()> {
        OpenWrtPlatform::write_identity(self, target, image)
    }

    fn restart_services(&self, target: Target) -> Result<Vec<String>> {
        OpenWrtPlatform::restart_services(self, target)
    }
}

/// Parse the `pon_data` section of `/etc/board.json`.
/// Kept as a free function so it can be unit-tested without a real device.
pub fn parse_identity_targets(raw: &[u8]) -> Result<Vec<(String, String, u64)>> {
    let json: Value = serde_json::from_slice(raw)
        .map_err(|e| Error::Platform(format!("cannot parse board.json: {}", e)))?;
    let targets = json
        .get("pon_data")
        .and_then(Value::as_object)
        .ok_or_else(|| Error::Platform("no pon_data target declared in board.json".into()))?;

    let mut result = Vec::new();
    for (id, entry) in targets {
        // Reject path-like target names early: they are passed to an external
        // helper and used as archive member names.
        if id.is_empty()
            || id.contains('/')
            || id.contains('\\')
            || id == "."
            || id == ".."
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(Error::Platform(format!(
                "unsafe pon_data target name in board.json: {:?}",
                id
            )));
        }
        let storage = entry
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("mtd")
            .to_string();
        let size = entry.get("size").and_then(Value::as_u64).unwrap_or(0);
        result.push((id.clone(), storage, size));
    }
    result.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(result)
}

/// RAII guard for the board-data lock.
pub struct DataLock {
    path: String,
}

impl Drop for DataLock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.path);
    }
}

// ---------------------------------------------------------------------------
// Mock platform for tests
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct MockPlatform {
    files: RefCell<HashMap<String, Vec<u8>>>,
    dirs: RefCell<Vec<String>>,
    commands: HashMap<String, CommandOutput>,
    now: Cell<u64>,
}

impl Clone for MockPlatform {
    fn clone(&self) -> Self {
        Self {
            files: RefCell::new(self.files.borrow().clone()),
            dirs: RefCell::new(self.dirs.borrow().clone()),
            commands: self.commands.clone(),
            now: Cell::new(self.now.get()),
        }
    }
}

impl MockPlatform {
    pub fn new() -> Self {
        Self {
            now: Cell::new(1_700_000_000),
            ..Default::default()
        }
    }

    pub fn with_file(self, path: &str, data: &[u8]) -> Self {
        self.files.borrow_mut().insert(path.into(), data.to_vec());
        self
    }

    pub fn with_dir(self, path: &str) -> Self {
        self.dirs.borrow_mut().push(path.into());
        self
    }

    pub fn with_command(
        mut self,
        key: &str,
        stdout: &[u8],
        stderr: &[u8],
        success: bool,
    ) -> Self {
        self.commands.insert(
            key.into(),
            CommandOutput {
                stdout: stdout.to_vec(),
                stderr: stderr.to_vec(),
                success,
                code: Some(if success { 0 } else { 1 }),
            },
        );
        self
    }

    pub fn with_now(self, now: u64) -> Self {
        self.now.set(now);
        self
    }

    pub fn file_data(&self, path: &str) -> Option<Vec<u8>> {
        self.files.borrow().get(path).cloned()
    }

    pub fn set_now(&self, now: u64) {
        self.now.set(now);
    }

    pub fn command_key(program: &str, args: &[&str]) -> String {
        let mut parts = vec![program];
        parts.extend_from_slice(args);
        parts.join(" ")
    }
}

impl Platform for MockPlatform {
    fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        self.files
            .borrow()
            .get(path)
            .cloned()
            .ok_or_else(|| Error::Io(format!("no such file: {}", path)))
    }

    fn write_file(&self, path: &str, data: &[u8]) -> Result<()> {
        self.files.borrow_mut().insert(path.to_string(), data.to_vec());
        Ok(())
    }

    fn file_exists(&self, path: &str) -> bool {
        self.files.borrow().contains_key(path)
            || self.dirs.borrow().iter().any(|d| d == path)
    }

    fn remove_file(&self, path: &str) -> Result<()> {
        self.files.borrow_mut().remove(path);
        Ok(())
    }

    fn create_dir_all(&self, path: &str) -> Result<()> {
        let mut dirs = self.dirs.borrow_mut();
        if !dirs.iter().any(|d| d == path) {
            dirs.push(path.to_string());
        }
        Ok(())
    }

    fn list_dir(&self, path: &str) -> Result<Vec<String>> {
        let prefix = format!("{}/", path.trim_end_matches('/'));
        let mut names: Vec<String> = self
            .files
            .borrow()
            .keys()
            .filter_map(|k| k.strip_prefix(&prefix))
            .filter(|rest| !rest.is_empty() && !rest.contains('/'))
            .map(str::to_string)
            .collect();
        names.dedup();
        names.sort();
        Ok(names)
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput> {
        let key = Self::command_key(program, args);
        self.commands
            .get(&key)
            .cloned()
            .ok_or_else(|| Error::Command {
                program: key,
                detail: "mock command not registered".into(),
            })
    }

    fn now(&self) -> u64 {
        self.now.get()
    }

    fn hostname(&self) -> String {
        "mock-openwrt".into()
    }

    fn identity_targets(&self) -> Result<Vec<(String, String, u64)>> {
        if !self.file_exists(BOARD_JSON) {
            return Ok(Vec::new());
        }
        parse_identity_targets(&self.read_file(BOARD_JSON)?)
    }

    fn read_identity(&self, target: &str) -> Result<Vec<u8>> {
        let key = format!("identity:{}", target);
        self.files
            .borrow()
            .get(&key)
            .cloned()
            .ok_or_else(|| Error::Io(format!("no identity image for {}", target)))
    }

    fn write_identity(&self, target: &str, image: &[u8]) -> Result<()> {
        self.write_file(&format!("identity:{}", target), image)
    }

    fn restart_services(&self, _target: Target) -> Result<Vec<String>> {
        Ok(vec![])
    }
}

/// Helper used by tests and by the CLI to build a stable temp path.
pub fn backup_path(name: &str) -> PathBuf {
    Path::new(BACKUP_DIR).join(format!("{}.tar.gz", name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_reads_and_writes() {
        let mut p = MockPlatform::new();
        p.write_file("/etc/config/pon", b"config xpon 'x'\n").unwrap();
        assert_eq!(
            p.file_data("/etc/config/pon").unwrap(),
            b"config xpon 'x'\n"
        );
        assert!(p.file_exists("/etc/config/pon"));
        p.remove_file("/etc/config/pon").unwrap();
        assert!(!p.file_exists("/etc/config/pon"));
    }

    #[test]
    fn identity_targets_parsed_from_board_json() {
        let raw = br#"{"pon_data":{"factory":{"type":"mtd","size":4096},"ri":{"type":"ubi","size":8192}}}"#;
        let targets = parse_identity_targets(raw).unwrap();
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0], ("factory".into(), "mtd".into(), 4096));
        assert_eq!(targets[1], ("ri".into(), "ubi".into(), 8192));
    }

    #[test]
    fn identity_targets_reject_unsafe_names() {
        let raw = br#"{"pon_data":{"../evil":{"type":"mtd","size":1}}}"#;
        assert!(parse_identity_targets(raw).is_err());
        let raw = br#"{"pon_data":{"ok":{"type":"mtd","size":1}}}"#;
        assert!(parse_identity_targets(raw).is_ok());
    }

    #[test]
    fn command_output_text_helpers() {
        let out = CommandOutput {
            stdout: b" hello \n".to_vec(),
            stderr: b"warn\n".to_vec(),
            success: true,
            code: Some(0),
        };
        assert_eq!(out.stdout_text(), "hello");
        assert_eq!(out.stderr_text(), "warn");
    }
}

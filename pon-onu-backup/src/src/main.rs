// SPDX-License-Identifier: GPL-2.0-only

//! Command-line interface for pon-onu-backup.
//!
//! All commands emit a JSON object on stdout so the LuCI frontend can parse
//! them uniformly. Diagnostics go to stderr and a non-zero exit code signals
//! failure. A minimal hand-written parser keeps the binary dependency-free
//! beyond the core library.

use std::collections::HashMap;
use std::process::ExitCode;

use pon_onu_backup::archive;
use pon_onu_backup::error::Result;
use pon_onu_backup::platform::{backup_path, OpenWrtPlatform, Platform, BACKUP_DIR};
use pon_onu_backup::provision;
use pon_onu_backup::snapshot::{self, RestoreOptions, Snapshot, TOOL_VERSION};
use pon_onu_backup::status as pon_status;
use pon_onu_backup::target::Target;
use pon_onu_backup::update;

fn print_json(value: serde_json::Value) {
    println!("{}", value);
}

fn ok(extra: serde_json::Value) -> ExitCode {
    let mut obj = serde_json::json!({ "ok": true });
    if let Some(map) = obj.as_object_mut() {
        if let Some(extra) = extra.as_object() {
            for (k, v) in extra {
                map.insert(k.clone(), v.clone());
            }
        }
    }
    print_json(obj);
    ExitCode::SUCCESS
}

fn fail(err: pon_onu_backup::Error) -> ExitCode {
    eprintln!("{}", err);
    print_json(serde_json::json!({
        "ok": false,
        "error": err.to_string()
    }));
    ExitCode::FAILURE
}

/// Parse `--key value` and `--key=value` into a map, returning positionals.
fn parse_args(args: &[String]) -> (Vec<String>, HashMap<String, String>) {
    let mut positional = Vec::new();
    let mut options = HashMap::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some(stripped) = arg.strip_prefix("--") {
            if let Some((key, value)) = stripped.split_once('=') {
                options.insert(key.to_string(), value.to_string());
            } else if i + 1 < args.len() {
                options.insert(stripped.to_string(), args[i + 1].clone());
                i += 1;
            } else {
                options.insert(stripped.to_string(), "true".to_string());
            }
        } else {
            positional.push(arg.clone());
        }
        i += 1;
    }
    (positional, options)
}

fn flag(options: &HashMap<String, String>, key: &str) -> bool {
    matches!(
        options.get(key).map(String::as_str),
        Some("true" | "1" | "yes")
    )
}

fn usage() -> ExitCode {
    eprintln!(
        "Usage:\n  \
         pon-onu-backup backup [--target pon|onu|all] [--name NAME] [--output PATH] [--skip-identity]\n  \
         pon-onu-backup restore <FILE> [--target pon|onu|all] [--force-target] [--skip-identity] [--skip-restart]\n  \
         pon-onu-backup list\n  \
         pon-onu-backup delete <NAME.tar.gz>\n  \
         pon-onu-backup provision --config '<json>' [--no-restart]\n  \
         pon-onu-backup config show\n  \
         pon-onu-backup link status | restart\n  \
         pon-onu-backup diagnose\n  \
         pon-onu-backup update check [--repo owner/repo]\n  \
         pon-onu-backup update install [--repo owner/repo]\n  \
         pon-onu-backup status\n  \
         pon-onu-backup --version"
    );
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    let all: Vec<String> = std::env::args().skip(1).collect();
    if all.is_empty() {
        return usage();
    }
    match run(&all) {
        Ok(code) => code,
        Err(e) => fail(e),
    }
}

fn run(args: &[String]) -> Result<ExitCode> {
    // PON_ONU_ROOT is an internal test hook that redirects all filesystem
    // access under a prefix. It is unset in normal operation.
    let platform = match std::env::var("PON_ONU_ROOT") {
        Ok(root) if !root.is_empty() => OpenWrtPlatform::with_root(&root),
        _ => OpenWrtPlatform::new(),
    };
    let command = args[0].as_str();
    let (positional, options) = parse_args(&args[1..]);

    match command {
        "--version" | "version" => {
            println!("{}", TOOL_VERSION);
            Ok(ExitCode::SUCCESS)
        }
        "backup" => cmd_backup(&platform, &options),
        "restore" => cmd_restore(&platform, &positional, &options),
        "list" => cmd_list(&platform, &options),
        "delete" => cmd_delete(&platform, &positional),
        "provision" => cmd_provision(&platform, &options),
        "config" => cmd_config(&platform, &positional),
        "link" => cmd_link(&platform, &positional),
        "diagnose" => cmd_diagnose(&platform),
        "update" => cmd_update(&platform, &positional, &options),
        "status" => cmd_status(&platform),
        _ => {
            eprintln!("unknown command: {}", command);
            Ok(usage())
        }
    }
}

fn cmd_backup<P: Platform>(platform: &P, options: &HashMap<String, String>) -> Result<ExitCode> {
    let target = options
        .get("target")
        .map(String::as_str)
        .unwrap_or("all")
        .parse::<Target>()?;

    let snapshot = Snapshot::collect_opt(platform, target, flag(options, "skip-identity"))?;
    let timestamp = snapshot.manifest.created_at;
    let name = options
        .get("name")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| format!("{}-{}-{}", target.name(), platform.hostname(), timestamp));

    // Reject path-like names before they reach the filesystem.
    if name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.starts_with('.')
    {
        return Err(pon_onu_backup::Error::InvalidArgument(format!(
            "unsafe backup name: {:?}",
            name
        )));
    }

    let filename = format!("{}.tar.gz", name);
    let output = options
        .get("output")
        .cloned()
        .unwrap_or_else(|| backup_path(&name).to_string_lossy().to_string());

    platform.create_dir_all(BACKUP_DIR)?;
    snapshot.write_to(platform, &output)?;

    let data = platform.read_file(&output)?;
    let size = data.len();
    Ok(ok(serde_json::json!({
        "file": filename,
        "path": output,
        "target": target.name(),
        "size": size,
        "files": snapshot.files.len(),
        "created_at": timestamp,
        "version": TOOL_VERSION,
    })))
}

fn cmd_restore<P: Platform>(
    platform: &P,
    positional: &[String],
    options: &HashMap<String, String>,
) -> Result<ExitCode> {
    let input = positional
        .first()
        .ok_or_else(|| pon_onu_backup::Error::InvalidArgument("restore needs a backup file".into()))?;

    // Accept either a bare name from the backup directory or an explicit path.
    let path = if input.contains('/') {
        input.clone()
    } else {
        backup_path(input.trim_end_matches(".tar.gz")).to_string_lossy().to_string()
    };

    let bytes = platform.read_file(&path)?;
    let (manifest, files) = archive::extract(&bytes)?;
    let target = options
        .get("target")
        .map(String::as_str)
        .unwrap_or("all")
        .parse::<Target>()?;
    let report = snapshot::restore(
        platform,
        &manifest,
        &files,
        target,
        &RestoreOptions {
            force_target: flag(options, "force-target"),
            skip_identity: flag(options, "skip-identity"),
            skip_restart: flag(options, "skip-restart"),
        },
    )?;

    Ok(ok(serde_json::json!({
        "report": report,
        "source": path,
    })))
}

fn cmd_list<P: Platform>(platform: &P, _options: &HashMap<String, String>) -> Result<ExitCode> {
    let names = snapshot::list_backups(platform)?;
    let mut entries = Vec::new();
    for name in &names {
        let path = backup_path(name.trim_end_matches(".tar.gz")).to_string_lossy().to_string();
        let size = platform
            .read_file(&path)
            .map(|d| d.len())
            .unwrap_or(0);
        let info = platform.read_file(&path).ok().and_then(|d| {
            archive::extract(&d).ok().map(|(m, _)| serde_json::json!({
                "target": m.target,
                "created_at": m.created_at,
                "version": m.tool_version,
            }))
        });
        entries.push(serde_json::json!({
            "name": name,
            "size": size,
            "info": info,
        }));
    }
    Ok(ok(serde_json::json!({ "backups": entries })))
}

fn cmd_delete<P: Platform>(platform: &P, positional: &[String]) -> Result<ExitCode> {
    let name = positional.first().ok_or_else(|| {
        pon_onu_backup::Error::InvalidArgument("delete needs a backup filename".into())
    })?;
    snapshot::delete_backup(platform, name)?;
    Ok(ok(serde_json::json!({ "deleted": name })))
}

fn cmd_link<P: Platform>(platform: &P, positional: &[String]) -> Result<ExitCode> {
    let action = positional.first().map(String::as_str).unwrap_or("status");
    match action {
        "status" => {
            let detail = pon_status::status(platform)?;
            Ok(ok(serde_json::json!({ "detail": detail })))
        }
        "restart" => {
            let result = pon_status::restart_link(platform)?;
            Ok(ok(result))
        }
        other => Err(pon_onu_backup::Error::InvalidArgument(format!(
            "unknown link action '{}'; expected status or restart",
            other
        ))),
    }
}

fn cmd_diagnose<P: Platform>(platform: &P) -> Result<ExitCode> {
    let result = pon_status::collect_diagnostics(platform)?;
    Ok(ok(result))
}

fn cmd_config<P: Platform>(platform: &P, positional: &[String]) -> Result<ExitCode> {
    let action = positional.first().map(String::as_str).unwrap_or("show");
    match action {
        "show" => {
            let cfg = provision::current_config(platform)?;
            Ok(ok(serde_json::to_value(&cfg).map_err(|e| {
                pon_onu_backup::Error::Platform(format!("serialize config: {}", e))
            })?))
        }
        other => Err(pon_onu_backup::Error::InvalidArgument(format!(
            "unknown config action '{}'; expected show",
            other
        ))),
    }
}

fn cmd_provision<P: Platform>(
    platform: &P,
    options: &HashMap<String, String>,
) -> Result<ExitCode> {
    let raw = options
        .get("config")
        .ok_or_else(|| pon_onu_backup::Error::InvalidArgument("provision needs --config '<json>'".into()))?;
    let config: provision::ProvisionConfig = serde_json::from_str(raw)
        .map_err(|e| pon_onu_backup::Error::InvalidArgument(format!("invalid config JSON: {}", e)))?;
    let report = provision::apply(platform, &config)?;
    Ok(ok(serde_json::json!({ "report": report })))
}

fn cmd_update<P: Platform>(
    platform: &P,
    positional: &[String],
    options: &HashMap<String, String>,
) -> Result<ExitCode> {
    let action = positional.first().map(String::as_str).unwrap_or("check");
    let repo = options
        .get("repo")
        .cloned()
        .unwrap_or_else(|| update::configured_repo(platform));

    match action {
        "check" => {
            let info = update::check(platform, &repo)?;
            Ok(ok(serde_json::json!({
                "update": info,
                "repo": repo,
            })))
        }
        "install" => {
            let message = update::install(platform, &repo)?;
            Ok(ok(serde_json::json!({
                "message": message,
                "repo": repo,
            })))
        }
        other => Err(pon_onu_backup::Error::InvalidArgument(format!(
            "unknown update action '{}'; expected check or install",
            other
        ))),
    }
}

fn cmd_status<P: Platform>(platform: &P) -> Result<ExitCode> {
    let targets = platform.identity_targets().unwrap_or_default();
    let mut uci = HashMap::new();
    for target in Target::ALL {
        for package in target.uci_packages() {
            let path = format!("/etc/config/{}", package);
            uci.insert(
                (*package).to_string(),
                platform.file_exists(&path),
            );
        }
    }
    let backups = snapshot::list_backups(platform)?;
    Ok(ok(serde_json::json!({
        "version": TOOL_VERSION,
        "identity_targets": targets.iter().map(|(id, kind, size)| {
            serde_json::json!({ "id": id, "type": kind, "size": size })
        }).collect::<Vec<_>>(),
        "uci_configs": uci,
        "backup_count": backups.len(),
    })))
}

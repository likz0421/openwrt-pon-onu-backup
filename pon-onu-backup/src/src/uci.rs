// SPDX-License-Identifier: GPL-2.0-only

//! Minimal UCI config-file reader/writer.
//!
//! OpenWrt UCI files are plain text with a small grammar. This module parses
//! and serialises that grammar so the one-click provisioning flow can edit
//! `/etc/config/pon` and `/etc/config/network` deterministically, without
//! spawning `uci` for every option and without touching unrelated sections.

use std::fmt::Write as _;

use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UciSection {
    pub kind: String,
    /// `Some(name)` for named sections, `None` for anonymous sections.
    pub name: Option<String>,
    pub options: Vec<(String, String)>,
    pub lists: Vec<(String, Vec<String>)>,
}

impl UciSection {
    fn new(kind: String, name: Option<String>) -> Self {
        Self {
            kind,
            name,
            options: Vec::new(),
            lists: Vec::new(),
        }
    }

    /// The logical name of the section.
    ///
    /// Named sections (`config interface 'wan'`) carry it in the header. Some
    /// UCI types — notably `config device` — are commonly written anonymously
    /// with a `name` option (`config device` + `option name 'br-lan'`). Treat
    /// that option as the name so lookups and de-duplication work for both
    /// styles instead of silently creating a second copy of the same device.
    pub fn effective_name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .or_else(|| self.get_option("name"))
    }

    pub fn set_option(&mut self, key: &str, value: &str) {
        if let Some((_, v)) = self.options.iter_mut().find(|(k, _)| k == key) {
            *v = value.to_string();
        } else {
            self.options.push((key.to_string(), value.to_string()));
        }
    }

    pub fn unset_option(&mut self, key: &str) {
        self.options.retain(|(k, _)| k != key);
    }

    pub fn get_option(&self, key: &str) -> Option<&str> {
        self.options
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn set_list(&mut self, key: &str, values: Vec<String>) {
        if let Some((_, v)) = self.lists.iter_mut().find(|(k, _)| k == key) {
            *v = values;
        } else {
            self.lists.push((key.to_string(), values));
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UciConfig {
    pub sections: Vec<UciSection>,
}

impl UciConfig {
    pub fn parse(text: &str) -> Result<Self> {
        let mut sections = Vec::new();
        let mut current: Option<UciSection> = None;

        for (lineno, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            // UCI values may contain spaces (`option dns '8.8.8.8 1.1.1.1'`)
            // and escaped quotes, so split on real shell-like tokens instead
            // of whitespace. Splitting on whitespace truncates such values and
            // corrupts the config on the next write.
            let tokens = tokenize(line).map_err(|e| {
                Error::Integrity(format!("line {}: {}", lineno + 1, e))
            })?;
            if tokens.is_empty() {
                continue;
            }

            let keyword = tokens[0].as_str();
            match keyword {
                "config" => {
                    if let Some(section) = current.take() {
                        sections.push(section);
                    }
                    let kind = tokens
                        .get(1)
                        .ok_or_else(|| {
                            Error::Integrity(format!("line {}: config without type", lineno + 1))
                        })?
                        .clone();
                    let name = tokens.get(2).cloned().filter(|s| !s.is_empty());
                    current = Some(UciSection::new(kind, name));
                }
                "option" | "list" => {
                    let section = current.as_mut().ok_or_else(|| {
                        Error::Integrity(format!(
                            "line {}: {} outside a section",
                            lineno + 1,
                            keyword
                        ))
                    })?;
                    let key = tokens.get(1).ok_or_else(|| {
                        Error::Integrity(format!("line {}: {} without key", lineno + 1, keyword))
                    })?;
                    let value = tokens.get(2).cloned().unwrap_or_default();
                    if keyword == "option" {
                        section.set_option(key, &value);
                    } else if let Some((_, values)) =
                        section.lists.iter_mut().find(|(k, _)| k == key)
                    {
                        values.push(value);
                    } else {
                        section.lists.push((key.to_string(), vec![value]));
                    }
                }
                _ => {
                    return Err(Error::Integrity(format!(
                        "line {}: unknown UCI statement {:?}",
                        lineno + 1,
                        keyword
                    )));
                }
            }
        }

        if let Some(section) = current {
            sections.push(section);
        }

        Ok(Self { sections })
    }

    /// Find a section by type and optional name.
    pub fn find(&self, kind: &str, name: Option<&str>) -> Option<&UciSection> {
        self.sections
            .iter()
            .find(|section| section.kind == kind && name.map_or(true, |n| section.effective_name() == Some(n)))
    }

    /// Find a section by type and name, or create it.
    ///
    /// Matching uses [`UciSection::effective_name`], so an existing anonymous
    /// `config device` with `option name 'X'` is updated in place instead of
    /// being duplicated by a new named section.
    pub fn ensure(&mut self, kind: &str, name: &str) -> &mut UciSection {
        if let Some(index) = self
            .sections
            .iter()
            .position(|section| section.kind == kind && section.effective_name() == Some(name))
        {
            return &mut self.sections[index];
        }
        self.sections.push(UciSection::new(kind.to_string(), Some(name.to_string())));
        self.sections.last_mut().unwrap()
    }

    /// Remove sections whose kind matches and whose name starts with prefix.
    pub fn remove_by_prefix(&mut self, kind: &str, prefix: &str) -> usize {
        let before = self.sections.len();
        self.sections.retain(|section| {
            !(section.kind == kind
                && section
                    .effective_name()
                    .map_or(false, |n| n.starts_with(prefix)))
        });
        before - self.sections.len()
    }

    pub fn serialize(&self) -> String {
        let mut out = String::new();
        for section in &self.sections {
            let _ = write!(out, "config {}", section.kind);
            if let Some(name) = &section.name {
                let _ = write!(out, " '{}'", escape(name));
            }
            out.push('\n');
            for (key, value) in &section.options {
                let _ = writeln!(out, "\toption {} '{}'", key, escape(value));
            }
            for (key, values) in &section.lists {
                for value in values {
                    let _ = writeln!(out, "\tlist {} '{}'", key, escape(value));
                }
            }
        }
        out
    }
}

/// Split a UCI line into shell-like tokens.
///
/// Handles single- and double-quoted values (which may contain spaces) and the
/// `\'`, `\"`, `\\` escapes that [`escape`] emits, so any value produced by
/// `serialize()` parses back byte-for-byte. Returns an error on an unterminated
/// quote rather than guessing.
fn tokenize(line: &str) -> std::result::Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && (bytes[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        if bytes[i] == b'\'' || bytes[i] == b'"' {
            let quote = bytes[i];
            i += 1;
            let mut value = String::new();
            let mut closed = false;
            while i < bytes.len() {
                let byte = bytes[i];
                if byte == b'\\' && i + 1 < bytes.len() {
                    let next = bytes[i + 1];
                    if next == b'\\' || next == b'\'' || next == b'"' {
                        value.push(next as char);
                        i += 2;
                        continue;
                    }
                    value.push('\\');
                    i += 1;
                    continue;
                }
                if byte == quote {
                    closed = true;
                    i += 1;
                    break;
                }
                let ch = line[i..].chars().next().unwrap();
                value.push(ch);
                i += ch.len_utf8();
            }
            if !closed {
                return Err(format!("unterminated quote in {:?}", line));
            }
            tokens.push(value);
        } else {
            let start = i;
            while i < bytes.len() && !(bytes[i] as char).is_whitespace() {
                i += 1;
            }
            tokens.push(line[start..i].to_string());
        }
    }

    Ok(tokens)
}

fn escape(value: &str) -> String {
    // UCI uses shell-like single quotes; escape embedded backslashes and
    // single quotes so passwords round-trip correctly.
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_named_and_anonymous_sections() {
        let text = "config interface 'wan'\n\toption proto 'pppoe'\n\toption username 'user'\n\nconfig device\n\toption name 'br-lan'\n\tlist ports 'lan1'\n\tlist ports 'lan2'\n";
        let cfg = UciConfig::parse(text).unwrap();
        assert_eq!(cfg.sections.len(), 2);
        assert_eq!(cfg.sections[0].kind, "interface");
        assert_eq!(cfg.sections[0].name.as_deref(), Some("wan"));
        assert_eq!(cfg.find("interface", Some("wan")).unwrap().get_option("proto"), Some("pppoe"));
        assert_eq!(cfg.sections[1].name, None);
        assert_eq!(cfg.sections[1].lists[0].1, vec!["lan1", "lan2"]);
    }

    #[test]
    fn sets_and_unsets_options() {
        let mut cfg = UciConfig::parse("config interface 'wan'\n\toption proto 'dhcp'\n").unwrap();
        let wan = cfg.ensure("interface", "wan");
        wan.set_option("proto", "pppoe");
        wan.set_option("username", "u");
        let wan = cfg.find("interface", Some("wan")).unwrap();
        assert_eq!(wan.get_option("proto"), Some("pppoe"));
        assert_eq!(wan.get_option("username"), Some("u"));
        assert_eq!(wan.options.len(), 2);
    }

    #[test]
    fn roundtrip_preserves_values() {
        let text = "config interface 'wan'\n\toption password 'p\\'x\\\\y'\n\tlist dns '1.1.1.1'\n";
        let cfg = UciConfig::parse(text).unwrap();
        let out = cfg.serialize();
        let cfg2 = UciConfig::parse(&out).unwrap();
        assert_eq!(cfg, cfg2);
    }

    #[test]
    fn preserves_values_with_spaces() {
        // Values with spaces are extremely common (`option dns '8.8.8.8 1.1.1.1'`,
        // `option description 'Home Router'`). They must survive a
        // parse -> serialize -> parse cycle without truncation.
        let text = "config interface 'wan'\n\toption password 'my pass word'\n\toption dns '8.8.8.8 1.1.1.1'\n\toption description 'Home Router'\n";
        let cfg = UciConfig::parse(text).unwrap();
        let wan = cfg.find("interface", Some("wan")).unwrap();
        assert_eq!(wan.get_option("password"), Some("my pass word"));
        assert_eq!(wan.get_option("dns"), Some("8.8.8.8 1.1.1.1"));
        assert_eq!(wan.get_option("description"), Some("Home Router"));

        let reparsed = UciConfig::parse(&cfg.serialize()).unwrap();
        let wan2 = reparsed.find("interface", Some("wan")).unwrap();
        assert_eq!(wan2.get_option("password"), Some("my pass word"));
        assert_eq!(wan2.get_option("dns"), Some("8.8.8.8 1.1.1.1"));
        assert_eq!(cfg, reparsed);
    }

    #[test]
    fn anonymous_device_matched_by_name_option() {
        // `config device` + `option name 'X'` must be found by ensure(), not
        // duplicated as a new named section.
        let text = "config device\n\toption name 'ct-wanup_100'\n\toption type '8021q'\n";
        let mut cfg = UciConfig::parse(text).unwrap();
        assert_eq!(
            cfg.find("device", Some("ct-wanup_100"))
                .and_then(|s| s.get_option("type")),
            Some("8021q")
        );
        cfg.ensure("device", "ct-wanup_100").set_option("vid", "100");
        assert_eq!(cfg.sections.len(), 1);
        assert_eq!(
            cfg.find("device", Some("ct-wanup_100"))
                .and_then(|s| s.get_option("vid")),
            Some("100")
        );

        // Prefix removal must also see the anonymous section.
        let mut cfg = UciConfig::parse(text).unwrap();
        assert_eq!(cfg.remove_by_prefix("device", "ct-wanup_"), 1);
        assert!(cfg.sections.is_empty());
    }

    #[test]
    fn rejects_unterminated_quote() {
        assert!(UciConfig::parse("config interface 'wan\n").is_err());
        assert!(UciConfig::parse("config interface 'wan'\n\toption x 'oops\n").is_err());
    }

    #[test]
    fn remove_by_prefix() {
        let text = "config device\n\toption name 'pon0.10'\nconfig device\n\toption name 'br-lan'\n";
        let mut cfg = UciConfig::parse(text).unwrap();
        // anonymous sections have no name; test with named ones
        let cfg2 = UciConfig::parse("config interface 'wan_6'\nconfig interface 'wan'\n").unwrap();
        let mut cfg2 = cfg2;
        assert_eq!(cfg2.remove_by_prefix("interface", "wan_"), 1);
        assert_eq!(cfg2.sections.len(), 1);
        assert_eq!(cfg.sections.len(), 2);
    }

    #[test]
    fn rejects_malformed_input() {
        assert!(UciConfig::parse("option proto 'x'\n").is_err());
        assert!(UciConfig::parse("config\n").is_err());
        assert!(UciConfig::parse("garbage line\n").is_err());
    }
}

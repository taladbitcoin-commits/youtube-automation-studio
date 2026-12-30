use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Builds the allowed Host allowlist from built-in loopback hosts plus `TRUSTED_HOSTS` env var.
pub fn trusted_hosts() -> HashSet<String> {
    let mut set = HashSet::new();
    for h in ["127.0.0.1", "localhost", "::1", "[::1]"] {
        set.insert(h.to_string());
    }
    if let Ok(extra) = std::env::var("TRUSTED_HOSTS") {
        for item in extra.split(',') {
            let trimmed = item.trim().to_lowercase();
            if !trimmed.is_empty() {
                set.insert(trimmed);
            }
        }
    }
    set
}

/// Strips port suffix from an HTTP `Host` header (handling IPv6 brackets).
pub fn normalize_host(raw: &str) -> String {
    let s = raw.trim().to_lowercase();
    if s.starts_with('[') {
        if let Some(end) = s.find(']') {
            return s[..=end].to_string();
        }
        return s;
    }
    s.split(':').next().unwrap_or(&s).to_string()
}

pub fn is_host_trusted(raw_host: &str, allowed: &HashSet<String>) -> bool {
    let norm = normalize_host(raw_host);
    allowed.contains(&norm) || allowed.contains(raw_host.trim().to_lowercase().as_str())
}

/// Constant-time equality comparison for API tokens to prevent timing side channels.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Validates a multi-channel workspace identifier (`[a-zA-Z0-9_-]{1,40}`).
pub fn sanitize_workspace(raw: Option<&str>) -> Option<String> {
    let name = raw.unwrap_or("default").trim();
    if name.is_empty() || name.len() > 40 {
        return None;
    }
    if name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Some(name.to_lowercase())
    } else {
        None
    }
}

/// Resolves the isolated data directory for a workspace.
/// Keeps `data_root` itself for `default` to preserve v0.1–v0.4 compatibility.
pub fn workspace_dir(data_root: &Path, workspace: &str) -> PathBuf {
    if workspace == "default" {
        data_root.to_path_buf()
    } else {
        data_root.join("workspaces").join(workspace)
    }
}

/// Lists all available workspace names starting with `"default"`.
pub fn list_workspaces(data_root: &Path) -> Vec<String> {
    let mut names = vec!["default".to_string()];
    let ws_root = data_root.join("workspaces");
    if let Ok(entries) = std::fs::read_dir(ws_root) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    if name != "default" && sanitize_workspace(Some(name)).is_some() {
                        names.push(name.to_string());
                    }
                }
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_validation_accepts_loopback_with_port_and_rejects_unknown() {
        let mut allowed = HashSet::new();
        allowed.insert("127.0.0.1".into());
        allowed.insert("localhost".into());
        allowed.insert("studio.lan".into());
        assert!(is_host_trusted("localhost:5077", &allowed));
        assert!(is_host_trusted("127.0.0.1:8080", &allowed));
        assert!(is_host_trusted("studio.lan:5077", &allowed));
        assert!(!is_host_trusted("evil.example:5077", &allowed));
    }

    #[test]
    fn constant_time_token_comparison_works() {
        assert!(constant_time_eq("abc-123", "abc-123"));
        assert!(!constant_time_eq("abc-123", "abc-124"));
        assert!(!constant_time_eq("short", "longer-token"));
    }

    #[test]
    fn workspace_name_sanitization_prevents_traversal() {
        assert_eq!(sanitize_workspace(None), Some("default".into()));
        assert_eq!(sanitize_workspace(Some("Gaming_TH-01")), Some("gaming_th-01".into()));
        assert_eq!(sanitize_workspace(Some("../escape")), None);
        assert_eq!(sanitize_workspace(Some("bad space")), None);
    }
}

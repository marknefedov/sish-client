use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TriggerMode {
    /// Keep the SSH tunnel connected whenever the tunnel is enabled.
    Always,
    /// Only connect the SSH tunnel while the local TCP port is accepting connections.
    #[default]
    OnLocalPort,
}

impl TriggerMode {
    pub fn label(&self) -> &'static str {
        match self {
            TriggerMode::Always => "Always on",
            TriggerMode::OnLocalPort => "When local port is open",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelConfig {
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub sish_host: String,
    #[serde(default = "default_sish_port")]
    pub sish_port: u16,
    #[serde(default = "default_username")]
    pub username: String,
    pub private_key_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_passphrase: Option<String>,
    pub subdomain: String,
    #[serde(default = "default_remote_port")]
    pub remote_port: u32,
    #[serde(default = "default_local_host")]
    pub local_host: String,
    pub local_port: u16,
    #[serde(default)]
    pub trigger_mode: TriggerMode,
    #[serde(default = "default_keepalive_interval")]
    pub keepalive_interval_secs: u64,
    #[serde(default = "default_keepalive_max")]
    pub keepalive_max: usize,
    #[serde(default = "default_poll_interval")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_stop_misses")]
    pub stop_after_misses: u32,
}

fn default_true() -> bool {
    true
}
fn default_sish_port() -> u16 {
    2222
}
fn default_remote_port() -> u32 {
    80
}
fn default_local_host() -> String {
    "127.0.0.1".to_string()
}
fn default_keepalive_interval() -> u64 {
    15
}
fn default_keepalive_max() -> usize {
    3
}
fn default_poll_interval() -> u64 {
    3
}
fn default_stop_misses() -> u32 {
    2
}
fn default_username() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "sish".to_string())
}

impl TunnelConfig {
    pub fn new_default() -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name: "New Tunnel".to_string(),
            enabled: true,
            sish_host: "tunnels.example.com".to_string(),
            sish_port: default_sish_port(),
            username: default_username(),
            private_key_path: default_private_key_path(),
            key_passphrase: None,
            subdomain: String::new(),
            remote_port: default_remote_port(),
            local_host: default_local_host(),
            local_port: 3773,
            trigger_mode: TriggerMode::OnLocalPort,
            keepalive_interval_secs: default_keepalive_interval(),
            keepalive_max: default_keepalive_max(),
            poll_interval_secs: default_poll_interval(),
            stop_after_misses: default_stop_misses(),
        }
    }

    pub fn example_t3_preset() -> Self {
        let subdomain = if cfg!(target_os = "macos") {
            "t3-mac"
        } else {
            "t3-win"
        };
        let mut cfg = Self::new_default();
        cfg.name = "T3 Code".to_string();
        cfg.subdomain = subdomain.to_string();
        cfg.local_port = 3773;
        // Start disabled on first run so we don't collide with any pre-existing manual tunnel.
        cfg.enabled = false;
        cfg
    }

    pub fn public_url(&self) -> String {
        let host = self.sish_host.trim();
        let sub = self.subdomain.trim();
        if self.remote_port == 80 || self.remote_port == 443 {
            if sub.is_empty() {
                format!("https://{host}")
            } else {
                format!("https://{sub}.{host}")
            }
        } else if sub.is_empty() {
            format!("tcp://{host}:{}", self.remote_port)
        } else {
            format!("tcp://{sub}.{host}:{}", self.remote_port)
        }
    }

    pub fn local_addr(&self) -> String {
        format!("{}:{}", self.local_host.trim(), self.local_port)
    }

    pub fn server_addr(&self) -> String {
        format!("{}:{}", self.sish_host.trim(), self.sish_port)
    }

    pub fn expanded_key_path(&self) -> PathBuf {
        expand_tilde(&self.private_key_path)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("Tunnel name cannot be empty".into());
        }
        if self.sish_host.trim().is_empty() {
            return Err("sish host cannot be empty".into());
        }
        if self.sish_port == 0 {
            return Err("sish SSH port must be > 0".into());
        }
        if self.subdomain.trim().is_empty() {
            return Err("Subdomain cannot be empty".into());
        }
        if self
            .subdomain
            .chars()
            .any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
        {
            return Err("Subdomain may only contain letters, digits, '-' and '.'".into());
        }
        if self.local_host.trim().is_empty() {
            return Err("Local host cannot be empty".into());
        }
        if self.local_port == 0 {
            return Err("Local port must be between 1 and 65535".into());
        }
        if self.private_key_path.trim().is_empty() {
            return Err("Private key path cannot be empty".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub start_minimized: bool,
    #[serde(default = "default_true")]
    pub auto_update: bool,
    /// TOFU known host keys: `"host:port" -> "<alg> <base64-pubkey>"`.
    #[serde(default)]
    pub known_hosts: HashMap<String, String>,
    #[serde(default)]
    pub tunnels: Vec<TunnelConfig>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            start_minimized: false,
            auto_update: true,
            known_hosts: HashMap::new(),
            tunnels: vec![TunnelConfig::example_t3_preset()],
        }
    }
}

pub fn config_path() -> PathBuf {
    if let Ok(custom) = std::env::var("SISH_CLIENT_CONFIG")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom);
    }
    let base = dirs::config_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("sish-client").join("config.toml")
}

pub fn load_or_create_config() -> (AppConfig, PathBuf) {
    let path = config_path();
    match load_config_from(&path) {
        Ok(cfg) => (cfg, path),
        Err(_) => {
            let cfg = AppConfig::default();
            let _ = save_config_to(&cfg, &path);
            (cfg, path)
        }
    }
}

pub fn load_config_from(path: &Path) -> Result<AppConfig> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read config from {}", path.display()))?;
    let cfg: AppConfig = toml::from_str(&raw)
        .with_context(|| format!("failed to parse TOML config {}", path.display()))?;
    Ok(cfg)
}

pub fn save_config_to(cfg: &AppConfig, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create config dir {}", parent.display()))?;
    }
    let serialized = toml::to_string_pretty(cfg).context("failed to serialize config to TOML")?;
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, serialized)
        .with_context(|| format!("failed to write temp config {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .or_else(|_| {
            // Windows rename fails if destination already exists on some filesystems
            let _ = fs::remove_file(path);
            fs::rename(&tmp, path)
        })
        .with_context(|| format!("failed to persist config to {}", path.display()))?;
    Ok(())
}

pub fn expand_tilde(path: &str) -> PathBuf {
    let trimmed = path.trim();
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    if trimmed == "~"
        && let Some(home) = dirs::home_dir()
    {
        return home;
    }
    PathBuf::from(trimmed)
}

pub fn default_private_key_path() -> String {
    if let Some(home) = dirs::home_dir() {
        // First check IdentityFile directives in ~/.ssh/config
        let ssh_cfg = home.join(".ssh").join("config");
        if let Ok(contents) = fs::read_to_string(&ssh_cfg) {
            for line in contents.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with('#') || trimmed.is_empty() {
                    continue;
                }
                let mut parts = trimmed.splitn(2, char::is_whitespace);
                if let (Some(key), Some(val)) = (parts.next(), parts.next())
                    && key.eq_ignore_ascii_case("IdentityFile")
                {
                    let candidate = val.trim().trim_matches('"');
                    if !candidate.is_empty() && expand_tilde(candidate).exists() {
                        return candidate.to_string();
                    }
                }
            }
        }
        for candidate in ["id_ed25519", "id_ecdsa", "id_rsa"] {
            let full = home.join(".ssh").join(candidate);
            if full.exists() {
                return format!("~/.ssh/{candidate}");
            }
        }
    }
    "~/.ssh/id_ed25519".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_url_formats_http_and_tcp() {
        let mut cfg = TunnelConfig::new_default();
        cfg.sish_host = "tunnels.example.com".into();
        cfg.subdomain = "t3-win".into();
        cfg.remote_port = 80;
        assert_eq!(cfg.public_url(), "https://t3-win.tunnels.example.com");

        cfg.remote_port = 8080;
        assert_eq!(cfg.public_url(), "tcp://t3-win.tunnels.example.com:8080");
    }

    #[test]
    fn legacy_auto_launch_is_ignored() {
        let cfg: AppConfig = toml::from_str("auto_launch = true\nstart_minimized = true").unwrap();
        assert!(cfg.start_minimized);
        assert!(!toml::to_string(&cfg).unwrap().contains("auto_launch"));
    }

    #[test]
    fn config_roundtrip_toml() {
        let dir = std::env::temp_dir().join(format!("sish-client-test-{}", Uuid::new_v4()));
        let path = dir.join("config.toml");
        let cfg = AppConfig::default();
        save_config_to(&cfg, &path).expect("save config");
        let loaded = load_config_from(&path).expect("load config");
        assert_eq!(cfg, loaded);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validation_catches_invalid_fields() {
        let mut cfg = TunnelConfig::new_default();
        cfg.subdomain = "bad domain!".into();
        assert!(cfg.validate().is_err());

        cfg.subdomain = "t3-win".into();
        cfg.local_port = 0;
        assert!(cfg.validate().is_err());

        cfg.local_port = 3773;
        assert!(cfg.validate().is_ok());
    }
}

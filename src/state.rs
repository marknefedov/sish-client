use crate::config::{AppConfig, TunnelConfig};
use crate::updater::UpdateStatus;
use chrono::{DateTime, Local, Utc};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelPhase {
    Disabled,
    WaitingForPort,
    Connecting,
    Connected,
    Reconnecting { attempt: u32, retry_in_secs: u64 },
    Error(String),
}

impl TunnelPhase {
    pub fn short_label(&self) -> String {
        match self {
            TunnelPhase::Disabled => "Stopped".to_string(),
            TunnelPhase::WaitingForPort => "Waiting for port".to_string(),
            TunnelPhase::Connecting => "Connecting...".to_string(),
            TunnelPhase::Connected => "Connected".to_string(),
            TunnelPhase::Reconnecting {
                attempt,
                retry_in_secs,
            } => format!("Reconnecting (#{attempt}, {retry_in_secs}s)"),
            TunnelPhase::Error(_) => "Error".to_string(),
        }
    }

    pub fn is_connected(&self) -> bool {
        matches!(self, TunnelPhase::Connected)
    }
}

#[derive(Debug, Clone)]
pub struct TunnelRuntime {
    pub phase: TunnelPhase,
    pub connected_since: Option<DateTime<Utc>>,
    pub active_connections: usize,
    pub total_connections: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub last_error: Option<String>,
    pub local_port_open: Option<bool>,
    pub assigned_port: Option<u32>,
}

impl TunnelRuntime {
    pub fn new(enabled: bool) -> Self {
        Self {
            phase: if enabled {
                TunnelPhase::Connecting
            } else {
                TunnelPhase::Disabled
            },
            connected_since: None,
            active_connections: 0,
            total_connections: 0,
            bytes_in: 0,
            bytes_out: 0,
            last_error: None,
            local_port_open: None,
            assigned_port: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            LogLevel::Info => "INFO",
            LogLevel::Warn => "WARN",
            LogLevel::Error => "ERR ",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub timestamp: DateTime<Local>,
    pub tunnel_id: Option<String>,
    pub tunnel_name: String,
    pub level: LogLevel,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverallStatus {
    Connected,
    Partial,
    Connecting,
    Idle,
    Error,
}

impl OverallStatus {
    pub fn tooltip(&self, connected: usize, enabled: usize) -> String {
        match self {
            OverallStatus::Connected => {
                format!("sish-client — {connected}/{enabled} tunnels connected")
            }
            OverallStatus::Partial => {
                format!("sish-client — {connected}/{enabled} tunnels connected")
            }
            OverallStatus::Connecting => "sish-client — connecting...".to_string(),
            OverallStatus::Idle => {
                if enabled == 0 {
                    "sish-client — no active tunnels".to_string()
                } else {
                    format!("sish-client — waiting for local ports ({enabled} watching)")
                }
            }
            OverallStatus::Error => "sish-client — tunnel error".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppSnapshot {
    pub config: AppConfig,
    pub runtimes: HashMap<String, TunnelRuntime>,
    pub logs: Vec<LogEntry>,
    pub update_status: UpdateStatus,
    pub quit_requested: bool,
}

impl AppSnapshot {
    pub fn counts(&self) -> (usize, usize) {
        let enabled = self.config.tunnels.iter().filter(|t| t.enabled).count();
        let connected = self
            .config
            .tunnels
            .iter()
            .filter(|t| {
                t.enabled
                    && self
                        .runtimes
                        .get(&t.id)
                        .is_some_and(|r| r.phase.is_connected())
            })
            .count();
        (connected, enabled)
    }

    pub fn overall_status(&self) -> OverallStatus {
        let mut enabled = 0usize;
        let mut connected = 0usize;
        let mut connecting = 0usize;
        let mut errors = 0usize;

        for t in &self.config.tunnels {
            if !t.enabled {
                continue;
            }
            enabled += 1;
            if let Some(rt) = self.runtimes.get(&t.id) {
                match &rt.phase {
                    TunnelPhase::Connected => connected += 1,
                    TunnelPhase::Connecting | TunnelPhase::Reconnecting { .. } => connecting += 1,
                    TunnelPhase::Error(_) => errors += 1,
                    TunnelPhase::WaitingForPort | TunnelPhase::Disabled => {}
                }
            }
        }

        if enabled == 0 {
            OverallStatus::Idle
        } else if connected == enabled {
            OverallStatus::Connected
        } else if connected > 0 {
            OverallStatus::Partial
        } else if errors > 0 && connecting == 0 {
            OverallStatus::Error
        } else if connecting > 0 {
            OverallStatus::Connecting
        } else {
            OverallStatus::Idle
        }
    }
}

#[derive(Debug, Clone)]
pub enum ManagerCommand {
    UpsertTunnel(Box<TunnelConfig>),
    DeleteTunnel(String),
    SetTunnelEnabled {
        id: String,
        enabled: bool,
    },
    ReconnectTunnel(String),
    ReconnectAll,
    UpdateAppSettings {
        auto_launch: Option<bool>,
        start_minimized: Option<bool>,
    },
    ClearLogs,
    ResetKnownHost(String),
    CheckForUpdates,
    InstallUpdate,
    SetSparkleManaged(bool),
    Shutdown,
}

#[derive(Clone)]
pub struct ManagerHandle {
    pub cmd_tx: mpsc::UnboundedSender<ManagerCommand>,
    pub snapshot_rx: watch::Receiver<Arc<AppSnapshot>>,
}

impl ManagerHandle {
    pub fn snapshot(&self) -> Arc<AppSnapshot> {
        self.snapshot_rx.borrow().clone()
    }

    pub fn send(&self, cmd: ManagerCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

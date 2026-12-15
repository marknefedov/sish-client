use crate::config::{AppConfig, TriggerMode, TunnelConfig, save_config_to};
use crate::ssh::{SshTunnelError, TrafficCounters, TunnelEvent, run_ssh_tunnel};
use crate::state::{
    AppSnapshot, LogEntry, LogLevel, ManagerCommand, ManagerHandle, TunnelPhase, TunnelRuntime,
};
use crate::updater::{
    UpdateStatus, check_github_release, detect_auto_update_disabled, download_and_install_update,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Local, Utc};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, mpsc, watch};
use tokio::task::JoinHandle;

const MAX_LOG_ENTRIES: usize = 500;
const INITIAL_BACKOFF_SECS: u64 = 3;
const MAX_BACKOFF_SECS: u64 = 30;
const STABLE_SESSION_RESET_SECS: u64 = 30;
const PORT_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const STATS_SYNC_INTERVAL: Duration = Duration::from_secs(1);
const UPDATE_CHECK_INITIAL_DELAY: Duration = Duration::from_secs(10);
const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60 * 24);

/// Owns the Tokio background runtime and exposes the cloneable `ManagerHandle`
/// for the UI and system tray to send commands and observe snapshots.
pub struct RunningManager {
    pub handle: ManagerHandle,
    _runtime: tokio::runtime::Runtime,
}

impl RunningManager {
    pub fn start(config: AppConfig, config_path: PathBuf) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("sish-manager")
            .build()
            .context("failed to initialize Tokio runtime for tunnel manager")?;

        let (handle, _join) = {
            let _guard = runtime.enter();
            spawn_manager_in_current_runtime(config, config_path)
        };

        Ok(Self {
            handle,
            _runtime: runtime,
        })
    }

    pub fn shutdown(self) {
        self.handle.send(ManagerCommand::Shutdown);
        self._runtime.shutdown_timeout(Duration::from_secs(3));
    }
}

/// Spawns the supervisor loop on the currently active Tokio runtime.
pub fn spawn_manager_in_current_runtime(
    config: AppConfig,
    config_path: PathBuf,
) -> (ManagerHandle, JoinHandle<()>) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let initial_runtimes = build_initial_runtimes(&config);
    let initial_update_status =
        match detect_auto_update_disabled(config.auto_update, config_path.parent()) {
            Some(reason) => UpdateStatus::Disabled(reason.description()),
            None => UpdateStatus::Idle,
        };
    let initial_snapshot = Arc::new(AppSnapshot {
        config: config.clone(),
        runtimes: initial_runtimes.clone(),
        logs: Vec::new(),
        update_status: initial_update_status.clone(),
        quit_requested: false,
    });
    let (snapshot_tx, snapshot_rx) = watch::channel(initial_snapshot);

    let manager = TunnelManager::new(
        config,
        config_path,
        initial_runtimes,
        initial_update_status,
        snapshot_tx,
    );
    let join = tokio::spawn(manager.run(cmd_rx));

    let handle = ManagerHandle {
        cmd_tx,
        snapshot_rx,
    };
    (handle, join)
}

/// Computes the exponential backoff delay (in seconds) for a 1-based retry attempt:
/// `3 -> 6 -> 12 -> 24 -> 30 -> 30 ...`.
pub fn backoff_secs_for_attempt(attempt: u32) -> u64 {
    let shift = attempt.saturating_sub(1).min(4);
    INITIAL_BACKOFF_SECS
        .saturating_mul(1u64 << shift)
        .min(MAX_BACKOFF_SECS)
}

/// Probes whether a local TCP service is accepting connections within 500ms.
pub async fn probe_local_port(host: &str, port: u16) -> bool {
    let host = host.trim();
    if host.is_empty() || port == 0 {
        return false;
    }
    matches!(
        tokio::time::timeout(PORT_PROBE_TIMEOUT, TcpStream::connect((host, port))).await,
        Ok(Ok(_))
    )
}

fn is_sleep_wake_jump(last_tick: SystemTime, now: SystemTime, threshold: Duration) -> bool {
    match now.duration_since(last_tick) {
        Ok(elapsed) => elapsed > threshold,
        Err(_) => false,
    }
}

fn build_initial_runtimes(config: &AppConfig) -> HashMap<String, TunnelRuntime> {
    let mut map = HashMap::with_capacity(config.tunnels.len());
    for t in &config.tunnels {
        let mut rt = TunnelRuntime::new(t.enabled);
        if t.enabled && t.trigger_mode == TriggerMode::OnLocalPort {
            rt.phase = TunnelPhase::WaitingForPort;
        }
        map.insert(t.id.clone(), rt);
    }
    map
}

struct TunnelWorker {
    generation: u64,
    cancel_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

enum WorkerEvent {
    StateUpdate {
        tunnel_id: String,
        generation: u64,
        phase: TunnelPhase,
        connected_since: Option<DateTime<Utc>>,
        local_port_open: Option<bool>,
        assigned_port: Option<u32>,
        last_error: Option<String>,
    },
    KnownHostLearned {
        server_addr: String,
        public_key: String,
    },
    Log {
        tunnel_id: Option<String>,
        tunnel_name: String,
        level: LogLevel,
        message: String,
    },
    UpdateStatus(UpdateStatus),
    RequestQuit,
}

struct TunnelManager {
    config: AppConfig,
    config_path: PathBuf,
    known_hosts: Arc<Mutex<HashMap<String, String>>>,
    workers: HashMap<String, TunnelWorker>,
    counters: HashMap<String, Arc<TrafficCounters>>,
    runtimes: HashMap<String, TunnelRuntime>,
    logs: VecDeque<LogEntry>,
    update_status: UpdateStatus,
    sparkle_managed: bool,
    quit_requested: bool,
    snapshot_tx: watch::Sender<Arc<AppSnapshot>>,
    next_generation: u64,
}

impl TunnelManager {
    fn new(
        config: AppConfig,
        config_path: PathBuf,
        runtimes: HashMap<String, TunnelRuntime>,
        update_status: UpdateStatus,
        snapshot_tx: watch::Sender<Arc<AppSnapshot>>,
    ) -> Self {
        let known_hosts = Arc::new(Mutex::new(config.known_hosts.clone()));
        Self {
            config,
            config_path,
            known_hosts,
            workers: HashMap::new(),
            counters: HashMap::new(),
            runtimes,
            logs: VecDeque::with_capacity(MAX_LOG_ENTRIES),
            update_status,
            sparkle_managed: false,
            quit_requested: false,
            snapshot_tx,
            next_generation: 1,
        }
    }

    async fn run(mut self, mut cmd_rx: mpsc::UnboundedReceiver<ManagerCommand>) {
        let (worker_tx, mut worker_rx) = mpsc::unbounded_channel::<WorkerEvent>();

        self.push_log(
            None,
            "System",
            LogLevel::Info,
            format!(
                "Tunnel manager started ({} tunnel(s) configured)",
                self.config.tunnels.len()
            ),
        );

        let initial_ids: Vec<String> = self
            .config
            .tunnels
            .iter()
            .filter(|t| t.enabled)
            .map(|t| t.id.clone())
            .collect();
        for id in initial_ids {
            self.start_worker(&id, &worker_tx);
        }
        if let UpdateStatus::Disabled(ref reason) = self.update_status {
            self.push_log(
                None,
                "Updater",
                LogLevel::Info,
                format!("Automatic updates disabled ({reason})"),
            );
        }

        self.publish_snapshot();

        let mut stats_interval = tokio::time::interval(STATS_SYNC_INTERVAL);
        stats_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Consume immediate first tick
        stats_interval.tick().await;

        let mut update_interval = tokio::time::interval_at(
            tokio::time::Instant::now() + UPDATE_CHECK_INITIAL_DELAY,
            UPDATE_CHECK_INTERVAL,
        );
        update_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(ManagerCommand::Shutdown) | None => {
                            self.push_log(
                                None,
                                "System",
                                LogLevel::Info,
                                "Shutting down tunnel manager",
                            );
                            self.publish_snapshot();
                            self.shutdown_all_workers().await;
                            break;
                        }
                        Some(command) => {
                            self.handle_command(command, &worker_tx).await;
                        }
                    }
                }
                ev = worker_rx.recv() => {
                    if let Some(event) = ev {
                        self.handle_worker_event(event);
                    }
                }
                _ = stats_interval.tick() => {
                    if self.sync_traffic_counters() {
                        self.publish_snapshot();
                    }
                }
                _ = update_interval.tick() => {
                    if !self.sparkle_managed
                        && !matches!(
                            self.update_status,
                            UpdateStatus::Disabled(_)
                                | UpdateStatus::Checking
                                | UpdateStatus::Downloading(_)
                        )
                    {
                        self.spawn_update_check(&worker_tx, false);
                    }
                }
            }
        }
    }

    async fn handle_command(
        &mut self,
        cmd: ManagerCommand,
        worker_tx: &mpsc::UnboundedSender<WorkerEvent>,
    ) {
        match cmd {
            ManagerCommand::UpsertTunnel(cfg) => {
                let cfg = *cfg;
                if let Err(err) = cfg.validate() {
                    self.push_log(
                        Some(cfg.id.clone()),
                        cfg.name.clone(),
                        LogLevel::Error,
                        format!("Invalid tunnel configuration: {err}"),
                    );
                    self.publish_snapshot();
                    return;
                }

                let id = cfg.id.clone();
                let name = cfg.name.clone();
                let enabled = cfg.enabled;

                if let Some(existing) = self.config.tunnels.iter_mut().find(|t| t.id == id) {
                    *existing = cfg;
                } else {
                    self.config.tunnels.push(cfg);
                }

                self.runtimes
                    .entry(id.clone())
                    .or_insert_with(|| TunnelRuntime::new(enabled));

                self.persist_config();
                self.push_log(
                    Some(id.clone()),
                    name,
                    LogLevel::Info,
                    "Saved tunnel configuration",
                );

                if enabled {
                    self.start_worker(&id, worker_tx);
                } else {
                    self.stop_worker(&id);
                    self.mark_runtime_disabled(&id);
                }
                self.publish_snapshot();
            }

            ManagerCommand::DeleteTunnel(id) => {
                let name = self
                    .config
                    .tunnels
                    .iter()
                    .find(|t| t.id == id)
                    .map(|t| t.name.clone())
                    .unwrap_or_else(|| id.clone());

                self.stop_worker(&id);
                self.config.tunnels.retain(|t| t.id != id);
                self.runtimes.remove(&id);
                self.counters.remove(&id);

                self.persist_config();
                self.push_log(None, name, LogLevel::Info, "Deleted tunnel");
                self.publish_snapshot();
            }

            ManagerCommand::SetTunnelEnabled { id, enabled } => {
                let Some(tunnel) = self.config.tunnels.iter_mut().find(|t| t.id == id) else {
                    return;
                };
                tunnel.enabled = enabled;
                let name = tunnel.name.clone();

                self.persist_config();
                if enabled {
                    self.push_log(Some(id.clone()), name, LogLevel::Info, "Enabled tunnel");
                    self.start_worker(&id, worker_tx);
                } else {
                    self.push_log(Some(id.clone()), name, LogLevel::Info, "Stopped tunnel");
                    self.stop_worker(&id);
                    self.mark_runtime_disabled(&id);
                }
                self.publish_snapshot();
            }

            ManagerCommand::ReconnectTunnel(id) => {
                let Some(tunnel) = self.config.tunnels.iter().find(|t| t.id == id) else {
                    return;
                };
                if !tunnel.enabled {
                    return;
                }
                let name = tunnel.name.clone();
                self.push_log(
                    Some(id.clone()),
                    name,
                    LogLevel::Info,
                    "Manual reconnect requested",
                );
                self.start_worker(&id, worker_tx);
                self.publish_snapshot();
            }

            ManagerCommand::ReconnectAll => {
                let ids: Vec<String> = self
                    .config
                    .tunnels
                    .iter()
                    .filter(|t| t.enabled)
                    .map(|t| t.id.clone())
                    .collect();
                self.push_log(
                    None,
                    "System",
                    LogLevel::Info,
                    format!("Reconnecting {} enabled tunnel(s)", ids.len()),
                );
                for id in ids {
                    self.start_worker(&id, worker_tx);
                }
                self.publish_snapshot();
            }

            ManagerCommand::UpdateAppSettings {
                auto_launch,
                start_minimized,
            } => {
                if let Some(val) = auto_launch {
                    self.config.auto_launch = val;
                }
                if let Some(val) = start_minimized {
                    self.config.start_minimized = val;
                }
                self.persist_config();
                self.publish_snapshot();
            }

            ManagerCommand::ClearLogs => {
                self.logs.clear();
                self.publish_snapshot();
            }

            ManagerCommand::ResetKnownHost(host_port) => {
                self.config.known_hosts.remove(&host_port);
                {
                    let mut guard = self.known_hosts.lock().await;
                    guard.remove(&host_port);
                }
                self.persist_config();
                self.push_log(
                    None,
                    "System",
                    LogLevel::Info,
                    format!("Reset known host key for {host_port}"),
                );
                self.publish_snapshot();
            }

            ManagerCommand::SetSparkleManaged(managed) => {
                self.sparkle_managed = managed;
                if managed && !matches!(self.update_status, UpdateStatus::Disabled(_)) {
                    self.update_status = UpdateStatus::SparkleManaged;
                    self.push_log(
                        None,
                        "Updater",
                        LogLevel::Info,
                        "macOS Sparkle 2 auto-updater active",
                    );
                    self.publish_snapshot();
                }
            }

            ManagerCommand::CheckForUpdates => {
                if self.sparkle_managed {
                    return;
                }
                if let UpdateStatus::Disabled(ref reason) = self.update_status {
                    let msg = format!("Update check skipped ({reason})");
                    self.push_log(None, "Updater", LogLevel::Info, msg);
                    self.publish_snapshot();
                    return;
                }
                self.spawn_update_check(worker_tx, true);
            }

            ManagerCommand::InstallUpdate => {
                let UpdateStatus::Available(update) = self.update_status.clone() else {
                    return;
                };
                self.update_status = UpdateStatus::Downloading(update.version.clone());
                self.push_log(
                    None,
                    "Updater",
                    LogLevel::Info,
                    format!("Downloading update v{}...", update.version),
                );
                self.publish_snapshot();

                let tx = worker_tx.clone();
                tokio::spawn(async move {
                    match download_and_install_update(&update).await {
                        Ok(true) => {
                            let _ = tx.send(WorkerEvent::Log {
                                tunnel_id: None,
                                tunnel_name: "Updater".to_string(),
                                level: LogLevel::Info,
                                message: format!(
                                    "Verified SHA-256 and launched installer for v{}; restarting...",
                                    update.version
                                ),
                            });
                            let _ = tx.send(WorkerEvent::RequestQuit);
                        }
                        Ok(false) => {
                            let _ = tx.send(WorkerEvent::Log {
                                tunnel_id: None,
                                tunnel_name: "Updater".to_string(),
                                level: LogLevel::Info,
                                message: format!(
                                    "Opened GitHub release page for v{}",
                                    update.version
                                ),
                            });
                            let _ = tx.send(WorkerEvent::UpdateStatus(UpdateStatus::Available(
                                update,
                            )));
                        }
                        Err(err) => {
                            let msg = format!("Update failed: {err:#}");
                            let _ = tx.send(WorkerEvent::Log {
                                tunnel_id: None,
                                tunnel_name: "Updater".to_string(),
                                level: LogLevel::Error,
                                message: msg.clone(),
                            });
                            let _ = tx.send(WorkerEvent::UpdateStatus(UpdateStatus::Error(msg)));
                        }
                    }
                });
            }

            ManagerCommand::Shutdown => {
                // Handled directly in `run`.
            }
        }
    }

    fn handle_worker_event(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::StateUpdate {
                tunnel_id,
                generation,
                phase,
                connected_since,
                local_port_open,
                assigned_port,
                last_error,
            } => {
                let is_current = self
                    .workers
                    .get(&tunnel_id)
                    .is_some_and(|w| w.generation == generation);
                if !is_current {
                    return;
                }

                let rt = self
                    .runtimes
                    .entry(tunnel_id.clone())
                    .or_insert_with(|| TunnelRuntime::new(true));
                rt.phase = phase;
                rt.connected_since = connected_since;
                rt.local_port_open = local_port_open;
                rt.assigned_port = assigned_port;
                rt.last_error = last_error;

                if let Some(counters) = self.counters.get(&tunnel_id) {
                    let (active, total, bytes_in, bytes_out) = counters.snapshot();
                    rt.active_connections = active;
                    rt.total_connections = total;
                    rt.bytes_in = bytes_in;
                    rt.bytes_out = bytes_out;
                }

                self.publish_snapshot();
            }

            WorkerEvent::KnownHostLearned {
                server_addr,
                public_key,
            } => {
                self.config.known_hosts.insert(server_addr, public_key);
                self.persist_config();
                self.publish_snapshot();
            }

            WorkerEvent::Log {
                tunnel_id,
                tunnel_name,
                level,
                message,
            } => {
                self.push_log(tunnel_id, tunnel_name, level, message);
                self.publish_snapshot();
            }

            WorkerEvent::UpdateStatus(status) => {
                self.update_status = status;
                self.publish_snapshot();
            }

            WorkerEvent::RequestQuit => {
                self.quit_requested = true;
                self.publish_snapshot();
            }
        }
    }

    fn spawn_update_check(
        &mut self,
        worker_tx: &mpsc::UnboundedSender<WorkerEvent>,
        verbose: bool,
    ) {
        self.update_status = UpdateStatus::Checking;
        self.publish_snapshot();
        let tx = worker_tx.clone();
        tokio::spawn(async move {
            match check_github_release().await {
                Ok(Some(update)) => {
                    let _ = tx.send(WorkerEvent::Log {
                        tunnel_id: None,
                        tunnel_name: "Updater".to_string(),
                        level: LogLevel::Info,
                        message: format!("Update available: v{}", update.version),
                    });
                    let _ = tx.send(WorkerEvent::UpdateStatus(UpdateStatus::Available(update)));
                }
                Ok(None) => {
                    if verbose {
                        let _ = tx.send(WorkerEvent::Log {
                            tunnel_id: None,
                            tunnel_name: "Updater".to_string(),
                            level: LogLevel::Info,
                            message: format!(
                                "sish-client v{} is up to date",
                                crate::updater::CURRENT_VERSION
                            ),
                        });
                    }
                    let _ = tx.send(WorkerEvent::UpdateStatus(UpdateStatus::UpToDate));
                }
                Err(err) => {
                    if verbose {
                        let _ = tx.send(WorkerEvent::Log {
                            tunnel_id: None,
                            tunnel_name: "Updater".to_string(),
                            level: LogLevel::Warn,
                            message: format!("Update check failed: {err:#}"),
                        });
                        let _ = tx.send(WorkerEvent::UpdateStatus(UpdateStatus::Error(
                            err.to_string(),
                        )));
                    } else {
                        let _ = tx.send(WorkerEvent::UpdateStatus(UpdateStatus::Idle));
                    }
                }
            }
        });
    }

    fn start_worker(&mut self, id: &str, worker_tx: &mpsc::UnboundedSender<WorkerEvent>) {
        self.stop_worker(id);

        let Some(cfg) = self.config.tunnels.iter().find(|t| t.id == id).cloned() else {
            return;
        };

        if !cfg.enabled {
            self.mark_runtime_disabled(id);
            return;
        }

        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);

        let counters = self
            .counters
            .entry(cfg.id.clone())
            .or_insert_with(|| Arc::new(TrafficCounters::default()))
            .clone();

        let rt = self
            .runtimes
            .entry(cfg.id.clone())
            .or_insert_with(|| TunnelRuntime::new(true));
        rt.phase = if cfg.trigger_mode == TriggerMode::OnLocalPort {
            TunnelPhase::WaitingForPort
        } else {
            TunnelPhase::Connecting
        };
        rt.connected_since = None;
        rt.assigned_port = None;
        rt.last_error = None;

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let known_hosts = self.known_hosts.clone();
        let tx = worker_tx.clone();
        let task = tokio::spawn(run_tunnel_worker(
            cfg.clone(),
            generation,
            known_hosts,
            counters,
            tx,
            cancel_rx,
        ));

        self.workers.insert(
            cfg.id,
            TunnelWorker {
                generation,
                cancel_tx,
                task,
            },
        );
    }

    fn stop_worker(&mut self, id: &str) {
        if let Some(worker) = self.workers.remove(id) {
            let _ = worker.cancel_tx.send(true);
            // Allow the cancelled task to send SSH disconnect asynchronously.
        }
    }

    async fn shutdown_all_workers(&mut self) {
        let mut tasks = Vec::with_capacity(self.workers.len());
        for (_, worker) in self.workers.drain() {
            let _ = worker.cancel_tx.send(true);
            tasks.push(worker.task);
        }

        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            for task in tasks {
                let _ = task.await;
            }
        })
        .await;
    }

    fn mark_runtime_disabled(&mut self, id: &str) {
        let rt = self
            .runtimes
            .entry(id.to_string())
            .or_insert_with(|| TunnelRuntime::new(false));
        rt.phase = TunnelPhase::Disabled;
        rt.connected_since = None;
        rt.assigned_port = None;
        rt.local_port_open = None;
        rt.last_error = None;
        if let Some(counters) = self.counters.get(id) {
            let (active, total, bytes_in, bytes_out) = counters.snapshot();
            rt.active_connections = active;
            rt.total_connections = total;
            rt.bytes_in = bytes_in;
            rt.bytes_out = bytes_out;
        }
    }

    fn sync_traffic_counters(&mut self) -> bool {
        let mut changed = false;
        for (id, counters) in &self.counters {
            let Some(rt) = self.runtimes.get_mut(id) else {
                continue;
            };
            let should_sync = rt.phase.is_connected() || rt.active_connections > 0;
            if !should_sync {
                continue;
            }
            let (active, total, bytes_in, bytes_out) = counters.snapshot();
            if rt.active_connections != active
                || rt.total_connections != total
                || rt.bytes_in != bytes_in
                || rt.bytes_out != bytes_out
            {
                rt.active_connections = active;
                rt.total_connections = total;
                rt.bytes_in = bytes_in;
                rt.bytes_out = bytes_out;
                changed = true;
            }
        }
        changed
    }

    fn persist_config(&mut self) {
        if let Err(err) = save_config_to(&self.config, &self.config_path) {
            tracing::error!(
                "Failed to save config to {}: {err:#}",
                self.config_path.display()
            );
            self.push_log(
                None,
                "System",
                LogLevel::Error,
                format!("Failed to save config: {err}"),
            );
        }
    }

    fn push_log(
        &mut self,
        tunnel_id: Option<String>,
        tunnel_name: impl Into<String>,
        level: LogLevel,
        message: impl Into<String>,
    ) {
        while self.logs.len() >= MAX_LOG_ENTRIES {
            self.logs.pop_front();
        }
        self.logs.push_back(LogEntry {
            timestamp: Local::now(),
            tunnel_id,
            tunnel_name: tunnel_name.into(),
            level,
            message: message.into(),
        });
    }

    fn publish_snapshot(&self) {
        let snapshot = Arc::new(AppSnapshot {
            config: self.config.clone(),
            runtimes: self.runtimes.clone(),
            logs: self.logs.iter().cloned().collect(),
            update_status: self.update_status.clone(),
            quit_requested: self.quit_requested,
        });
        let _ = self.snapshot_tx.send(snapshot);
    }
}

enum SessionExitReason {
    WorkerCancelled,
    SystemWake,
    LocalPortClosed,
    Ended(Result<(), SshTunnelError>),
}

async fn run_tunnel_worker(
    cfg: TunnelConfig,
    generation: u64,
    known_hosts: Arc<Mutex<HashMap<String, String>>>,
    counters: Arc<TrafficCounters>,
    worker_tx: mpsc::UnboundedSender<WorkerEvent>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    if !cfg.enabled {
        send_state(
            &worker_tx,
            &cfg.id,
            generation,
            TunnelPhase::Disabled,
            None,
            None,
            None,
            None,
        );
        return;
    }

    let poll_secs = cfg.poll_interval_secs.max(1);
    let poll_dur = Duration::from_secs(poll_secs);
    let wake_threshold = Duration::from_secs(poll_secs + 20);
    let stop_misses = cfg.stop_after_misses.max(1);

    let mut last_tick = SystemTime::now();
    let mut attempt: u32 = 0;

    loop {
        if *cancel_rx.borrow() {
            return;
        }

        // In OnLocalPort mode, wait until the local service is listening before connecting.
        if cfg.trigger_mode == TriggerMode::OnLocalPort {
            let port_open = tokio::select! {
                biased;
                _ = wait_cancelled(&mut cancel_rx) => return,
                open = probe_local_port(&cfg.local_host, cfg.local_port) => open,
            };

            if !port_open {
                send_state(
                    &worker_tx,
                    &cfg.id,
                    generation,
                    TunnelPhase::WaitingForPort,
                    None,
                    Some(false),
                    None,
                    None,
                );

                let mut ticker = tokio::time::interval(poll_dur);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                ticker.tick().await;

                loop {
                    tokio::select! {
                        biased;
                        _ = wait_cancelled(&mut cancel_rx) => return,
                        _ = ticker.tick() => {
                            let now = SystemTime::now();
                            let _ = is_sleep_wake_jump(last_tick, now, wake_threshold);
                            last_tick = now;

                            let open = tokio::select! {
                                biased;
                                _ = wait_cancelled(&mut cancel_rx) => return,
                                open = probe_local_port(&cfg.local_host, cfg.local_port) => open,
                            };
                            if open {
                                send_log(
                                    &worker_tx,
                                    &cfg,
                                    LogLevel::Info,
                                    format!("Local port {} is open; starting tunnel", cfg.local_addr()),
                                );
                                attempt = 0;
                                break;
                            }
                        }
                    }
                }
            }
        }

        let local_port_state = if cfg.trigger_mode == TriggerMode::OnLocalPort {
            Some(true)
        } else {
            None
        };

        send_state(
            &worker_tx,
            &cfg.id,
            generation,
            TunnelPhase::Connecting,
            None,
            local_port_state,
            None,
            None,
        );
        send_log(
            &worker_tx,
            &cfg,
            LogLevel::Info,
            format!("Connecting to {} ({})", cfg.server_addr(), cfg.public_url()),
        );

        let (ssh_event_tx, mut ssh_event_rx) = mpsc::unbounded_channel::<TunnelEvent>();
        let (session_cancel_tx, session_cancel_rx) = watch::channel(false);

        let ssh_fut = run_ssh_tunnel(
            &cfg,
            known_hosts.clone(),
            counters.clone(),
            ssh_event_tx,
            session_cancel_rx,
        );
        tokio::pin!(ssh_fut);

        let mut watcher = tokio::time::interval(poll_dur);
        watcher.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        watcher.tick().await;

        last_tick = SystemTime::now();
        let mut connected_at: Option<tokio::time::Instant> = None;
        let mut consecutive_misses: u32 = 0;
        let mut ssh_events_closed = false;

        let exit_reason = loop {
            tokio::select! {
                biased;
                _ = wait_cancelled(&mut cancel_rx) => {
                    let _ = session_cancel_tx.send(true);
                    break SessionExitReason::WorkerCancelled;
                }
                maybe_ev = ssh_event_rx.recv(), if !ssh_events_closed => {
                    match maybe_ev {
                        Some(ev) => {
                            if let Some(when) = handle_ssh_event(ev, &cfg, generation, local_port_state, &worker_tx) {
                                connected_at = Some(when);
                            }
                        }
                        None => {
                            ssh_events_closed = true;
                        }
                    }
                }
                res = &mut ssh_fut => {
                    break SessionExitReason::Ended(res);
                }
                _ = watcher.tick() => {
                    let now = SystemTime::now();
                    if is_sleep_wake_jump(last_tick, now, wake_threshold) {
                        last_tick = now;
                        send_log(
                            &worker_tx,
                            &cfg,
                            LogLevel::Info,
                            "System sleep/wake detected; reconnecting tunnel",
                        );
                        let _ = session_cancel_tx.send(true);
                        break SessionExitReason::SystemWake;
                    }
                    last_tick = now;

                    if cfg.trigger_mode == TriggerMode::OnLocalPort {
                        let open = tokio::select! {
                            biased;
                            _ = wait_cancelled(&mut cancel_rx) => {
                                let _ = session_cancel_tx.send(true);
                                break SessionExitReason::WorkerCancelled;
                            }
                            open = probe_local_port(&cfg.local_host, cfg.local_port) => open,
                        };
                        if open {
                            consecutive_misses = 0;
                        } else {
                            consecutive_misses += 1;
                            if consecutive_misses >= stop_misses {
                                send_log(
                                    &worker_tx,
                                    &cfg,
                                    LogLevel::Info,
                                    format!(
                                        "Local port {} closed ({consecutive_misses} consecutive misses); pausing tunnel",
                                        cfg.local_addr()
                                    ),
                                );
                                let _ = session_cancel_tx.send(true);
                                break SessionExitReason::LocalPortClosed;
                            }
                        }
                    }
                }
            }
        };

        // Give the SSH session a short grace period to send cancel_tcpip_forward & Disconnect.
        if !matches!(exit_reason, SessionExitReason::Ended(_)) {
            let _ = tokio::time::timeout(Duration::from_secs(3), &mut ssh_fut).await;
        }

        // Drain any remaining events emitted just before session exit.
        while let Ok(ev) = ssh_event_rx.try_recv() {
            let _ = handle_ssh_event(ev, &cfg, generation, local_port_state, &worker_tx);
        }

        match exit_reason {
            SessionExitReason::WorkerCancelled => {
                return;
            }
            SessionExitReason::SystemWake => {
                attempt = 0;
                continue;
            }
            SessionExitReason::LocalPortClosed => {
                attempt = 0;
                send_state(
                    &worker_tx,
                    &cfg.id,
                    generation,
                    TunnelPhase::WaitingForPort,
                    None,
                    Some(false),
                    None,
                    None,
                );
                continue;
            }
            SessionExitReason::Ended(Ok(())) => {
                if connected_at
                    .is_some_and(|t| t.elapsed() >= Duration::from_secs(STABLE_SESSION_RESET_SECS))
                {
                    attempt = 0;
                }
                attempt = attempt.saturating_add(1);
                let retry_in = backoff_secs_for_attempt(attempt);
                send_state(
                    &worker_tx,
                    &cfg.id,
                    generation,
                    TunnelPhase::Reconnecting {
                        attempt,
                        retry_in_secs: retry_in,
                    },
                    None,
                    local_port_state,
                    None,
                    None,
                );
                if sleep_backoff(retry_in, &mut cancel_rx, &mut last_tick, wake_threshold, &mut attempt).await {
                    return;
                }
            }
            SessionExitReason::Ended(Err(err)) => {
                if err.permanent {
                    send_state(
                        &worker_tx,
                        &cfg.id,
                        generation,
                        TunnelPhase::Error(err.message.clone()),
                        None,
                        local_port_state,
                        None,
                        Some(err.message.clone()),
                    );
                    send_log(&worker_tx, &cfg, LogLevel::Error, err.message);
                    // Remain in Error state until manually reconnected, edited, or disabled.
                    wait_cancelled(&mut cancel_rx).await;
                    return;
                }

                if connected_at
                    .is_some_and(|t| t.elapsed() >= Duration::from_secs(STABLE_SESSION_RESET_SECS))
                {
                    attempt = 0;
                }
                attempt = attempt.saturating_add(1);
                let retry_in = backoff_secs_for_attempt(attempt);
                send_state(
                    &worker_tx,
                    &cfg.id,
                    generation,
                    TunnelPhase::Reconnecting {
                        attempt,
                        retry_in_secs: retry_in,
                    },
                    None,
                    local_port_state,
                    None,
                    Some(err.message.clone()),
                );
                send_log(
                    &worker_tx,
                    &cfg,
                    LogLevel::Warn,
                    format!("{} — retrying in {retry_in}s (attempt #{attempt})", err.message),
                );
                if sleep_backoff(retry_in, &mut cancel_rx, &mut last_tick, wake_threshold, &mut attempt).await {
                    return;
                }
            }
        }
    }
}

/// Sleeps for `secs` seconds or until cancelled. Returns `true` if cancelled.
async fn sleep_backoff(
    secs: u64,
    cancel_rx: &mut watch::Receiver<bool>,
    last_tick: &mut SystemTime,
    wake_threshold: Duration,
    attempt: &mut u32,
) -> bool {
    let sleep_start = SystemTime::now();
    tokio::select! {
        biased;
        _ = wait_cancelled(cancel_rx) => true,
        _ = tokio::time::sleep(Duration::from_secs(secs)) => {
            let now = SystemTime::now();
            if is_sleep_wake_jump(sleep_start, now, wake_threshold + Duration::from_secs(secs)) {
                *attempt = 0;
            }
            *last_tick = now;
            false
        }
    }
}

fn handle_ssh_event(
    event: TunnelEvent,
    cfg: &TunnelConfig,
    generation: u64,
    local_port_state: Option<bool>,
    worker_tx: &mpsc::UnboundedSender<WorkerEvent>,
) -> Option<tokio::time::Instant> {
    match event {
        TunnelEvent::Connected { assigned_port } => {
            send_state(
                worker_tx,
                &cfg.id,
                generation,
                TunnelPhase::Connected,
                Some(Utc::now()),
                local_port_state,
                Some(assigned_port),
                None,
            );
            send_log(
                worker_tx,
                cfg,
                LogLevel::Info,
                format!("Connected: {} -> {}", cfg.public_url(), cfg.local_addr()),
            );
            Some(tokio::time::Instant::now())
        }
        TunnelEvent::KnownHostLearned {
            server_addr,
            public_key,
        } => {
            let _ = worker_tx.send(WorkerEvent::KnownHostLearned {
                server_addr,
                public_key,
            });
            None
        }
        TunnelEvent::Log { level, message } => {
            send_log(worker_tx, cfg, level, message);
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn send_state(
    worker_tx: &mpsc::UnboundedSender<WorkerEvent>,
    tunnel_id: &str,
    generation: u64,
    phase: TunnelPhase,
    connected_since: Option<DateTime<Utc>>,
    local_port_open: Option<bool>,
    assigned_port: Option<u32>,
    last_error: Option<String>,
) {
    let _ = worker_tx.send(WorkerEvent::StateUpdate {
        tunnel_id: tunnel_id.to_string(),
        generation,
        phase,
        connected_since,
        local_port_open,
        assigned_port,
        last_error,
    });
}

fn send_log(
    worker_tx: &mpsc::UnboundedSender<WorkerEvent>,
    cfg: &TunnelConfig,
    level: LogLevel,
    message: impl Into<String>,
) {
    let _ = worker_tx.send(WorkerEvent::Log {
        tunnel_id: Some(cfg.id.clone()),
        tunnel_name: cfg.name.clone(),
        level,
        message: message.into(),
    });
}

async fn wait_cancelled(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    while cancel_rx.changed().await.is_ok() {
        if *cancel_rx.borrow() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::load_config_from;
    use tokio::net::TcpListener;
    use uuid::Uuid;

    #[test]
    fn backoff_progression_doubles_and_caps_at_30s() {
        assert_eq!(backoff_secs_for_attempt(1), 3);
        assert_eq!(backoff_secs_for_attempt(2), 6);
        assert_eq!(backoff_secs_for_attempt(3), 12);
        assert_eq!(backoff_secs_for_attempt(4), 24);
        assert_eq!(backoff_secs_for_attempt(5), 30);
        assert_eq!(backoff_secs_for_attempt(6), 30);
        assert_eq!(backoff_secs_for_attempt(100), 30);
    }

    #[test]
    fn sleep_wake_jump_detection_triggers_past_threshold() {
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let threshold = Duration::from_secs(23);
        assert!(!is_sleep_wake_jump(base, base + Duration::from_secs(3), threshold));
        assert!(!is_sleep_wake_jump(base, base + Duration::from_secs(23), threshold));
        assert!(is_sleep_wake_jump(base, base + Duration::from_secs(24), threshold));
        // Clock going backwards should not trigger wake jump
        assert!(!is_sleep_wake_jump(base + Duration::from_secs(10), base, threshold));
    }

    #[tokio::test]
    async fn probe_local_port_detects_open_and_closed() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral listener");
        let port = listener.local_addr().unwrap().port();

        assert!(probe_local_port("127.0.0.1", port).await);

        drop(listener);
        assert!(!probe_local_port("127.0.0.1", port).await);
    }

    async fn wait_for_snapshot<F>(
        rx: &mut watch::Receiver<Arc<AppSnapshot>>,
        mut predicate: F,
    ) -> Arc<AppSnapshot>
    where
        F: FnMut(&AppSnapshot) -> bool,
    {
        {
            let current = rx.borrow().clone();
            if predicate(&current) {
                return current;
            }
        }
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                rx.changed().await.expect("snapshot channel open");
                let snap = rx.borrow().clone();
                if predicate(&snap) {
                    return snap;
                }
            }
        })
        .await
        .expect("timed out waiting for expected snapshot")
    }

    #[tokio::test]
    async fn manager_commands_upsert_delete_settings_known_host_and_clear_logs() {
        let temp_dir = std::env::temp_dir().join(format!("sish-mgr-test-{}", Uuid::new_v4()));
        let cfg_path = temp_dir.join("config.toml");

        let mut initial = AppConfig::default();
        initial.tunnels.clear();
        initial.known_hosts.insert(
            "example.com:2222".to_string(),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey".to_string(),
        );

        let (mut handle, join) = spawn_manager_in_current_runtime(initial, cfg_path.clone());

        // 1. Upsert a disabled tunnel
        let mut tunnel = TunnelConfig::new_default();
        tunnel.name = "Local API".to_string();
        tunnel.subdomain = "local-api".to_string();
        tunnel.enabled = false;
        let tunnel_id = tunnel.id.clone();

        handle.send(ManagerCommand::UpsertTunnel(Box::new(tunnel.clone())));
        let snap = wait_for_snapshot(&mut handle.snapshot_rx, |s| {
            s.config.tunnels.iter().any(|t| t.id == tunnel_id)
        })
        .await;
        assert_eq!(snap.config.tunnels.len(), 1);
        assert_eq!(snap.config.tunnels[0].name, "Local API");
        assert_eq!(
            snap.runtimes.get(&tunnel_id).map(|r| &r.phase),
            Some(&TunnelPhase::Disabled)
        );
        assert!(!snap.logs.is_empty());

        // Verify persisted on disk
        let persisted = load_config_from(&cfg_path).expect("persisted config readable");
        assert_eq!(persisted.tunnels.len(), 1);
        assert_eq!(persisted.tunnels[0].id, tunnel_id);

        // 2. Update app settings
        handle.send(ManagerCommand::UpdateAppSettings {
            auto_launch: Some(true),
            start_minimized: Some(true),
        });
        let snap = wait_for_snapshot(&mut handle.snapshot_rx, |s| {
            s.config.auto_launch && s.config.start_minimized
        })
        .await;
        assert!(snap.config.auto_launch);
        assert!(snap.config.start_minimized);

        // 3. Reset known host
        handle.send(ManagerCommand::ResetKnownHost("example.com:2222".into()));
        let snap = wait_for_snapshot(&mut handle.snapshot_rx, |s| {
            !s.config.known_hosts.contains_key("example.com:2222")
        })
        .await;
        assert!(snap.config.known_hosts.is_empty());

        // 4. Clear logs
        handle.send(ManagerCommand::ClearLogs);
        let snap = wait_for_snapshot(&mut handle.snapshot_rx, |s| s.logs.is_empty()).await;
        assert!(snap.logs.is_empty());

        // 5. Delete tunnel
        handle.send(ManagerCommand::DeleteTunnel(tunnel_id.clone()));
        let snap = wait_for_snapshot(&mut handle.snapshot_rx, |s| s.config.tunnels.is_empty()).await;
        assert!(!snap.runtimes.contains_key(&tunnel_id));

        let persisted = load_config_from(&cfg_path).expect("persisted config after delete");
        assert!(persisted.tunnels.is_empty());
        assert!(persisted.known_hosts.is_empty());

        // 6. Clean shutdown
        handle.send(ManagerCommand::Shutdown);
        tokio::time::timeout(Duration::from_secs(3), join)
            .await
            .expect("manager shuts down promptly")
            .expect("manager task finished cleanly");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}

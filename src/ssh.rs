use crate::config::TunnelConfig;
use crate::state::LogLevel;
use russh::ChannelOpenFailure;
use russh::client::{self, ChannelOpenHandle, Config as SshConfig, Handler, Msg, Session};
use russh::keys::{Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, mpsc, watch};

const SSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const SSH_OP_TIMEOUT: Duration = Duration::from_secs(15);
const SSH_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const LOCAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Shared atomic counters for a tunnel's forwarded TCP connections and traffic.
#[derive(Debug, Default)]
pub struct TrafficCounters {
    pub active_connections: AtomicUsize,
    pub total_connections: AtomicU64,
    pub bytes_in: AtomicU64,
    pub bytes_out: AtomicU64,
}

impl TrafficCounters {
    pub fn snapshot(&self) -> (usize, u64, u64, u64) {
        (
            self.active_connections.load(Ordering::Relaxed),
            self.total_connections.load(Ordering::Relaxed),
            self.bytes_in.load(Ordering::Relaxed),
            self.bytes_out.load(Ordering::Relaxed),
        )
    }
}

/// Events emitted by an active SSH tunnel session back to the supervisor.
#[derive(Debug, Clone)]
pub enum TunnelEvent {
    Connected {
        assigned_port: u32,
    },
    KnownHostLearned {
        server_addr: String,
        public_key: String,
    },
    Log {
        level: LogLevel,
        message: String,
    },
}

/// Error returned when an SSH tunnel fails to start or terminates unexpectedly.
#[derive(Debug, Clone)]
pub struct SshTunnelError {
    pub message: String,
    /// True for configuration, key, authentication, or host-key mismatch errors
    /// that require user action rather than tight automatic retries.
    pub permanent: bool,
}

impl SshTunnelError {
    pub fn transient(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            permanent: false,
        }
    }

    pub fn permanent(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            permanent: true,
        }
    }
}

impl fmt::Display for SshTunnelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SshTunnelError {}

/// RAII guard that increments `active_connections` and `total_connections` on
/// creation and guarantees `active_connections` is decremented on drop (even on
/// error, cancellation, or panic).
struct ActiveConnGuard {
    counters: Arc<TrafficCounters>,
}

impl ActiveConnGuard {
    fn new(counters: Arc<TrafficCounters>) -> Self {
        counters.active_connections.fetch_add(1, Ordering::Relaxed);
        counters.total_connections.fetch_add(1, Ordering::Relaxed);
        Self { counters }
    }
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.counters
            .active_connections
            .fetch_sub(1, Ordering::Relaxed);
    }
}

/// Wraps an `AsyncRead + AsyncWrite` stream (the SSH channel side) to track
/// live inbound (`bytes_in`) and outbound (`bytes_out`) traffic counters.
struct CountingStream<T> {
    inner: T,
    counters: Arc<TrafficCounters>,
}

impl<T> CountingStream<T> {
    fn new(inner: T, counters: Arc<TrafficCounters>) -> Self {
        Self { inner, counters }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for CountingStream<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let res = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &res {
            let delta = buf.filled().len().saturating_sub(before);
            if delta > 0 {
                self.counters
                    .bytes_in
                    .fetch_add(delta as u64, Ordering::Relaxed);
            }
        }
        res
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for CountingStream<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let res = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = &res
            && *n > 0
        {
            self.counters
                .bytes_out
                .fetch_add(*n as u64, Ordering::Relaxed);
        }
        res
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

struct TunnelSshHandler {
    server_addr: String,
    local_host: String,
    local_port: u16,
    known_hosts: Arc<Mutex<HashMap<String, String>>>,
    counters: Arc<TrafficCounters>,
    event_tx: mpsc::UnboundedSender<TunnelEvent>,
    host_key_error: Arc<StdMutex<Option<String>>>,
}

impl Handler for TunnelSshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let pubkey = server_public_key.public_key();
        let openssh = match pubkey.to_openssh() {
            Ok(encoded) => encoded.trim().to_string(),
            Err(err) => {
                let msg = format!(
                    "Failed to encode server host key for {}: {err}",
                    self.server_addr
                );
                if let Ok(mut guard) = self.host_key_error.lock() {
                    *guard = Some(msg.clone());
                }
                tracing::error!("{msg}");
                let _ = self.event_tx.send(TunnelEvent::Log {
                    level: LogLevel::Error,
                    message: msg,
                });
                return Ok(false);
            }
        };

        let fingerprint = pubkey.fingerprint(HashAlg::Sha256).to_string();
        let mut hosts = self.known_hosts.lock().await;
        match hosts.get(&self.server_addr) {
            None => {
                hosts.insert(self.server_addr.clone(), openssh.clone());
                drop(hosts);
                let msg = format!(
                    "Trusted new host key for {} ({fingerprint})",
                    self.server_addr
                );
                tracing::info!("{msg}");
                let _ = self.event_tx.send(TunnelEvent::KnownHostLearned {
                    server_addr: self.server_addr.clone(),
                    public_key: openssh,
                });
                let _ = self.event_tx.send(TunnelEvent::Log {
                    level: LogLevel::Info,
                    message: msg,
                });
                Ok(true)
            }
            Some(existing) if existing.trim() == openssh => Ok(true),
            Some(_) => {
                drop(hosts);
                let reason = format!(
                    "Host key mismatch for {} — reset known host if the server was reinstalled",
                    self.server_addr
                );
                if let Ok(mut guard) = self.host_key_error.lock() {
                    *guard = Some(reason.clone());
                }
                let log_msg = format!("{reason} (presented {fingerprint})");
                tracing::error!("{log_msg}");
                let _ = self.event_tx.send(TunnelEvent::Log {
                    level: LogLevel::Error,
                    message: log_msg,
                });
                Ok(false)
            }
        }
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<Msg>,
        _connected_address: &str,
        _connected_port: u32,
        originator_address: &str,
        originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let local_host = self.local_host.clone();
        let local_port = self.local_port;
        let counters = self.counters.clone();
        let event_tx = self.event_tx.clone();
        let peer = format!("{originator_address}:{originator_port}");

        // Spawn so connecting to the local service never blocks the SSH session event loop.
        tokio::spawn(async move {
            let connect_res = tokio::time::timeout(
                LOCAL_CONNECT_TIMEOUT,
                TcpStream::connect((local_host.as_str(), local_port)),
            )
            .await;

            match connect_res {
                Ok(Ok(mut local_stream)) => {
                    let _ = local_stream.set_nodelay(true);
                    reply.accept().await;
                    let _guard = ActiveConnGuard::new(counters.clone());
                    let mut ssh_stream = CountingStream::new(channel.into_stream(), counters);
                    if let Err(err) =
                        tokio::io::copy_bidirectional(&mut local_stream, &mut ssh_stream).await
                    {
                        tracing::debug!(
                            "Forwarded stream from {peer} to {local_host}:{local_port} closed: {err}"
                        );
                    }
                }
                Ok(Err(err)) => {
                    reply.reject(ChannelOpenFailure::ConnectFailed).await;
                    let msg = format!(
                        "Failed to connect to local service {local_host}:{local_port} for {peer}: {err}"
                    );
                    tracing::warn!("{msg}");
                    let _ = event_tx.send(TunnelEvent::Log {
                        level: LogLevel::Warn,
                        message: msg,
                    });
                }
                Err(_) => {
                    reply.reject(ChannelOpenFailure::ConnectFailed).await;
                    let msg = format!(
                        "Timed out connecting to local service {local_host}:{local_port} for {peer}"
                    );
                    tracing::warn!("{msg}");
                    let _ = event_tx.send(TunnelEvent::Log {
                        level: LogLevel::Warn,
                        message: msg,
                    });
                }
            }
        });

        Ok(())
    }
}

/// Runs a single SSH reverse tunnel session until cancelled or disconnected.
///
/// Returns `Ok(())` when cleanly stopped via `cancel_rx`, or `Err(SshTunnelError)`
/// when connection, authentication, port forwarding, or the active session fails.
pub async fn run_ssh_tunnel(
    cfg: &TunnelConfig,
    known_hosts: Arc<Mutex<HashMap<String, String>>>,
    counters: Arc<TrafficCounters>,
    event_tx: mpsc::UnboundedSender<TunnelEvent>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<(), SshTunnelError> {
    if *cancel_rx.borrow() {
        return Ok(());
    }

    let key_path = cfg.expanded_key_path();
    let passphrase = cfg
        .key_passphrase
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let key = tokio::task::spawn_blocking(move || {
        load_private_key_blocking(&key_path, passphrase.as_deref())
    })
    .await
    .map_err(|err| SshTunnelError::permanent(format!("Private key loader task failed: {err}")))??;

    if *cancel_rx.borrow() {
        return Ok(());
    }

    let mut ssh_config = SshConfig::default();
    ssh_config.keepalive_interval = Some(Duration::from_secs(cfg.keepalive_interval_secs.max(5)));
    ssh_config.keepalive_max = cfg.keepalive_max.max(1);
    ssh_config.nodelay = true;
    let ssh_config = Arc::new(ssh_config);

    let server_addr = cfg.server_addr();
    let host_key_error: Arc<StdMutex<Option<String>>> = Arc::new(StdMutex::new(None));
    let handler = TunnelSshHandler {
        server_addr: server_addr.clone(),
        local_host: cfg.local_host.trim().to_string(),
        local_port: cfg.local_port,
        known_hosts,
        counters,
        event_tx: event_tx.clone(),
        host_key_error: host_key_error.clone(),
    };

    let target = (cfg.sish_host.trim().to_string(), cfg.sish_port);
    let mut session = tokio::select! {
        biased;
        _ = wait_cancelled(&mut cancel_rx) => return Ok(()),
        res = tokio::time::timeout(
            SSH_CONNECT_TIMEOUT,
            client::connect(ssh_config, target, handler),
        ) => match res {
            Ok(Ok(session)) => session,
            Ok(Err(err)) => {
                if let Some(reason) = host_key_error.lock().ok().and_then(|g| g.clone()) {
                    return Err(SshTunnelError::permanent(reason));
                }
                return Err(classify_connect_error(&server_addr, err));
            }
            Err(_) => {
                return Err(SshTunnelError::transient(format!(
                    "SSH connection to {server_addr} timed out"
                )));
            }
        }
    };

    let hash_alg = if matches!(key.algorithm(), Algorithm::Rsa { .. }) {
        tokio::select! {
            biased;
            _ = wait_cancelled(&mut cancel_rx) => {
                disconnect_gracefully(&session, None).await;
                return Ok(());
            }
            res = tokio::time::timeout(SSH_OP_TIMEOUT, session.best_supported_rsa_hash()) => {
                match res {
                    Ok(Ok(opt)) => opt.flatten(),
                    Ok(Err(err)) => {
                        return Err(SshTunnelError::transient(format!(
                            "Failed to negotiate RSA hash algorithm with {server_addr}: {err}"
                        )));
                    }
                    Err(_) => {
                        return Err(SshTunnelError::transient(format!(
                            "Timed out negotiating RSA hash algorithm with {server_addr}"
                        )));
                    }
                }
            }
        }
    } else {
        None
    };

    let key_with_hash = PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
    let username = cfg.username.trim();
    let auth_res = tokio::select! {
        biased;
        _ = wait_cancelled(&mut cancel_rx) => {
            disconnect_gracefully(&session, None).await;
            return Ok(());
        }
        res = tokio::time::timeout(
            SSH_OP_TIMEOUT,
            session.authenticate_publickey(username, key_with_hash),
        ) => match res {
            Ok(Ok(auth_res)) => auth_res,
            Ok(Err(err)) => {
                return Err(SshTunnelError::transient(format!(
                    "SSH authentication error for '{username}' on {server_addr}: {err}"
                )));
            }
            Err(_) => {
                return Err(SshTunnelError::transient(format!(
                    "SSH authentication timed out on {server_addr}"
                )));
            }
        }
    };

    if !auth_res.success() {
        disconnect_gracefully(&session, None).await;
        return Err(SshTunnelError::permanent(format!(
            "SSH public key authentication rejected for user '{username}' on {server_addr}"
        )));
    }

    let subdomain = cfg.subdomain.trim().to_string();
    let assigned = tokio::select! {
        biased;
        _ = wait_cancelled(&mut cancel_rx) => {
            disconnect_gracefully(&session, None).await;
            return Ok(());
        }
        res = tokio::time::timeout(
            SSH_OP_TIMEOUT,
            session.tcpip_forward(&subdomain, cfg.remote_port),
        ) => match res {
            Ok(Ok(assigned)) => assigned,
            Ok(Err(russh::Error::RequestDenied)) => {
                disconnect_gracefully(&session, None).await;
                return Err(SshTunnelError::transient(format!(
                    "Server denied reverse forward for '{subdomain}:{}' (subdomain may already be in use)",
                    cfg.remote_port
                )));
            }
            Ok(Err(err)) => {
                return Err(SshTunnelError::transient(format!(
                    "Reverse forward request failed for '{subdomain}:{}': {err}",
                    cfg.remote_port
                )));
            }
            Err(_) => {
                return Err(SshTunnelError::transient(format!(
                    "Reverse forward request timed out for '{subdomain}:{}'",
                    cfg.remote_port
                )));
            }
        }
    };

    let effective_port = if assigned != 0 {
        assigned
    } else {
        cfg.remote_port
    };
    let _ = event_tx.send(TunnelEvent::Connected {
        assigned_port: effective_port,
    });

    let cancelled = tokio::select! {
        biased;
        _ = wait_cancelled(&mut cancel_rx) => true,
        res = &mut session => {
            return match res {
                Ok(()) => Err(SshTunnelError::transient(format!(
                    "SSH server {server_addr} closed the connection"
                ))),
                Err(russh::Error::KeepaliveTimeout) => Err(SshTunnelError::transient(format!(
                    "SSH keepalive timed out for {server_addr}"
                ))),
                Err(err) => Err(SshTunnelError::transient(format!(
                    "SSH session to {server_addr} disconnected: {err}"
                ))),
            };
        }
    };

    if cancelled {
        let cancel_port = if cfg.remote_port == 0 && assigned != 0 {
            assigned
        } else {
            cfg.remote_port
        };
        disconnect_gracefully(&session, Some((&subdomain, cancel_port))).await;
    }

    Ok(())
}

async fn disconnect_gracefully<H: Handler>(
    session: &client::Handle<H>,
    forward_to_cancel: Option<(&str, u32)>,
) {
    if let Some((addr, port)) = forward_to_cancel {
        let _ = tokio::time::timeout(
            SSH_SHUTDOWN_TIMEOUT,
            session.cancel_tcpip_forward(addr, port),
        )
        .await;
    }
    let _ = tokio::time::timeout(
        SSH_SHUTDOWN_TIMEOUT,
        session.disconnect(russh::Disconnect::ByApplication, "stopped", "en"),
    )
    .await;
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

fn classify_connect_error(server_addr: &str, err: russh::Error) -> SshTunnelError {
    match err {
        russh::Error::UnknownKey => SshTunnelError::permanent(format!(
            "Host key mismatch for {server_addr} — reset known host if the server was reinstalled"
        )),
        other => SshTunnelError::transient(format!(
            "Failed to connect to SSH server {server_addr}: {other}"
        )),
    }
}

pub(crate) fn load_private_key_blocking(
    path: &Path,
    passphrase: Option<&str>,
) -> Result<PrivateKey, SshTunnelError> {
    match russh::keys::load_secret_key(path, passphrase) {
        Ok(key) => Ok(key),
        Err(russh::keys::Error::IO(err)) => match err.kind() {
            io::ErrorKind::NotFound => Err(SshTunnelError::permanent(format!(
                "Private key file not found: {}",
                path.display()
            ))),
            io::ErrorKind::PermissionDenied => Err(SshTunnelError::permanent(format!(
                "Permission denied reading private key: {}",
                path.display()
            ))),
            _ => Err(SshTunnelError::permanent(format!(
                "Failed to read private key {}: {err}",
                path.display()
            ))),
        },
        Err(russh::keys::Error::KeyIsEncrypted) => Err(SshTunnelError::permanent(format!(
            "Private key {} is encrypted — set a passphrase in tunnel settings",
            path.display()
        ))),
        Err(russh::keys::Error::SshKey(err)) => {
            if matches!(err, russh::keys::ssh_key::Error::Encrypted) {
                Err(SshTunnelError::permanent(format!(
                    "Private key {} is encrypted — set a passphrase in tunnel settings",
                    path.display()
                )))
            } else if passphrase.is_some()
                && matches!(
                    err,
                    russh::keys::ssh_key::Error::Crypto
                        | russh::keys::ssh_key::Error::FormatEncoding
                        | russh::keys::ssh_key::Error::Encoding(_)
                )
            {
                Err(SshTunnelError::permanent(format!(
                    "Failed to decrypt private key {} — check your passphrase ({err})",
                    path.display()
                )))
            } else {
                Err(SshTunnelError::permanent(format!(
                    "Invalid SSH private key {}: {err}",
                    path.display()
                )))
            }
        }
        Err(
            russh::keys::Error::Pad(_)
            | russh::keys::Error::Unpad(_)
            | russh::keys::Error::Pkcs8(_),
        ) if passphrase.is_some() => Err(SshTunnelError::permanent(format!(
            "Failed to decrypt private key {} — wrong passphrase or corrupt key",
            path.display()
        ))),
        Err(russh::keys::Error::KeyIsCorrupt | russh::keys::Error::CouldNotReadKey) => {
            Err(SshTunnelError::permanent(format!(
                "Private key {} is corrupt or in an unrecognized format",
                path.display()
            )))
        }
        Err(err) => Err(SshTunnelError::permanent(format!(
            "Failed to load private key {}: {err}",
            path.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn missing_private_key_returns_permanent_error() {
        let missing = PathBuf::from("nonexistent_sish_client_key_file_12345");
        let err = load_private_key_blocking(&missing, None).unwrap_err();
        assert!(err.permanent);
        assert!(
            err.message.contains("not found"),
            "unexpected error: {}",
            err.message
        );
    }

    #[test]
    fn active_conn_guard_always_decrements_on_drop() {
        let counters = Arc::new(TrafficCounters::default());
        {
            let _g1 = ActiveConnGuard::new(counters.clone());
            let _g2 = ActiveConnGuard::new(counters.clone());
            assert_eq!(counters.active_connections.load(Ordering::Relaxed), 2);
            assert_eq!(counters.total_connections.load(Ordering::Relaxed), 2);
        }
        assert_eq!(counters.active_connections.load(Ordering::Relaxed), 0);
        assert_eq!(counters.total_connections.load(Ordering::Relaxed), 2);
    }
}

//! Local TCP port forwarding over the shared `russh` transport (ARK-110).
//!
//! Each local rule binds a `std::net::TcpListener` on a loopback address and
//! runs a single worker thread. That thread enters the connection manager with
//! [`RusshConnectionManager::with_session`], so every accepted connection opens
//! a `direct-tcpip` channel on the transport the terminal and metrics already
//! own (ADR 0007). The accept loop and the per-connection pumps run as tokio
//! tasks on the manager runtime; OS threads stay bounded at one per rule.
//!
//! Remote forwarding (`ssh -R`) is not implemented: it needs the server to open
//! `forwarded-tcpip` channels back into the client handler, which this build
//! does not expose yet. [`PortForwarder::start`] reports it as
//! [`ForwardError::Unsupported`] with the Spanish label `reenvío remoto (-R)`.
//!
//! Stopping a rule drops the listener, asks the worker to exit through an
//! atomic flag and joins it; live tunnels are aborted when the loop ends.

use std::{
    collections::HashMap,
    net::TcpListener,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
    thread::JoinHandle,
    time::Duration,
};

use arka_application::{
    validate_forward_rule, ActiveForward, ForwardError, ForwardHandle, ForwardId, ForwardRule,
    PortForwarder, SshAuthKind, SshConnectionKey, SshManagerError,
};
use arka_domain::{AuthMethod, Host};
use tokio::io::copy_bidirectional;

use crate::{ssh::ClientSession, ssh_manager::RusshConnectionManager};

/// How often an idle accept loop checks the shutdown flag. The listener is
/// non-blocking, so shutdown never waits on a dead peer.
const ACCEPT_IDLE: Duration = Duration::from_millis(50);

/// Locks a `std::sync::Mutex` without panicking on poisoning.
///
/// A poisoned mutex only means another thread panicked while holding it; the
/// registry is plain data and stays usable, so recovering is safer than
/// unwrapping in production.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Derives the secret-free transport key from a saved host.
fn connection_key(host: &Host) -> SshConnectionKey {
    let auth_kind = match host.auth() {
        AuthMethod::Password => SshAuthKind::Password,
        AuthMethod::PrivateKey { .. } => SshAuthKind::PrivateKey,
        AuthMethod::Agent => SshAuthKind::Agent,
    };
    SshConnectionKey {
        host_id: host.id(),
        hostname: host.hostname().to_owned(),
        port: host.port(),
        username: host.username().to_owned(),
        auth_kind,
    }
}

/// One worker per local rule: its shutdown flag and join handle.
struct RuleControl {
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Forwards and worker controls, guarded together so `start` and `stop` never
/// observe a half-registered rule.
#[derive(Default)]
struct ForwardInner {
    forwards: Vec<ActiveForward>,
    controls: HashMap<ForwardId, RuleControl>,
}

/// `PortForwarder` backed by the shared `russh` connection manager.
pub struct RusshPortForwarder {
    manager: Arc<RusshConnectionManager>,
    inner: Mutex<ForwardInner>,
    next_id: AtomicU64,
}

impl RusshPortForwarder {
    #[must_use]
    pub fn new(manager: Arc<RusshConnectionManager>) -> Self {
        Self { manager, inner: Mutex::new(ForwardInner::default()), next_id: AtomicU64::new(0) }
    }
}

impl PortForwarder for RusshPortForwarder {
    fn start(&self, host: &Host, rule: ForwardRule) -> Result<ForwardHandle, ForwardError> {
        validate_forward_rule(&rule)?;

        let (bind, bind_port, target_host, target_port) = match &rule {
            ForwardRule::Local { bind, bind_port, target_host, target_port } => {
                (bind.clone(), *bind_port, target_host.clone(), *target_port)
            }
            ForwardRule::Remote { .. } => {
                return Err(ForwardError::Unsupported("reenvío remoto (-R)".to_owned()));
            }
        };

        let listener = TcpListener::bind((bind.as_str(), bind_port)).map_err(|error| {
            ForwardError::Backend(format!("no se pudo escuchar en {bind}:{bind_port}: {error}"))
        })?;
        listener.set_nonblocking(true).map_err(|error| {
            ForwardError::Backend(format!("no se pudo preparar el listener de reenvío: {error}"))
        })?;

        let key = connection_key(host);
        // Pre-warm the shared transport so authentication or connection failures
        // are reported by `start` instead of silently killing the worker.
        self.manager
            .with_session(&key, |_session| Box::pin(async { Ok::<(), SshManagerError>(()) }))
            .map_err(|error| {
                ForwardError::Backend(format!("no se pudo abrir el transporte SSH: {error}"))
            })?;

        let id = ForwardId::new(self.next_id.fetch_add(1, Ordering::Relaxed).saturating_add(1));
        let handle = ForwardHandle::new(id);
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let manager = Arc::clone(&self.manager);
        let thread = std::thread::Builder::new()
            .name(format!("arka-forward-{id}"))
            .spawn(move || {
                let _ = manager.with_session(&key, move |session| {
                    Box::pin(run_forward_loop(session, listener, target_host, target_port, flag))
                });
            })
            .map_err(|error| {
                ForwardError::Backend(format!("no se pudo lanzar el hilo de reenvío: {error}"))
            })?;

        let mut inner = lock(&self.inner);
        inner.forwards.push(ActiveForward { handle, host_id: host.id(), rule });
        inner.controls.insert(id, RuleControl { shutdown, thread: Some(thread) });
        Ok(handle)
    }

    fn stop(&self, handle: ForwardHandle) -> Result<(), ForwardError> {
        let control = {
            let mut inner = lock(&self.inner);
            let control =
                inner.controls.remove(&handle.id).ok_or(ForwardError::NotFound(handle.id))?;
            inner.forwards.retain(|forward| forward.handle != handle);
            control
        };

        control.shutdown.store(true, Ordering::Release);
        if let Some(thread) = control.thread {
            if thread.join().is_err() {
                return Err(ForwardError::Backend(
                    "el hilo de reenvío terminó de forma inesperada".to_owned(),
                ));
            }
        }
        Ok(())
    }

    fn list(&self) -> Vec<ActiveForward> {
        lock(&self.inner).forwards.clone()
    }
}

/// Accepts local connections until `shutdown` is set, spawning one pump task per
/// connection on the manager runtime.
async fn run_forward_loop(
    session: Arc<ClientSession>,
    listener: TcpListener,
    target_host: String,
    target_port: u16,
    shutdown: Arc<AtomicBool>,
) -> Result<(), SshManagerError> {
    let listener = tokio::net::TcpListener::from_std(listener).map_err(|error| {
        SshManagerError::Io(format!("no se pudo activar el listener de reenvío: {error}"))
    })?;
    let mut connections: Vec<tokio::task::JoinHandle<()>> = Vec::new();

    while !shutdown.load(Ordering::Acquire) {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _peer)) => {
                    let session = Arc::clone(&session);
                    let target_host = target_host.clone();
                    connections.push(tokio::spawn(async move {
                        let _ = pump_connection(session, stream, target_host, target_port).await;
                    }));
                }
                Err(_) => tokio::time::sleep(ACCEPT_IDLE).await,
            },
            () = tokio::time::sleep(ACCEPT_IDLE) => {}
        }
        connections.retain(|connection| !connection.is_finished());
    }

    for connection in connections {
        connection.abort();
    }
    Ok(())
}

/// Tunnels one accepted local socket through a `direct-tcpip` channel.
async fn pump_connection(
    session: Arc<ClientSession>,
    mut tcp: tokio::net::TcpStream,
    target_host: String,
    target_port: u16,
) -> Result<(), SshManagerError> {
    let channel = session
        .channel_open_direct_tcpip(target_host.as_str(), u32::from(target_port), "127.0.0.1", 0)
        .await
        .map_err(|error| {
            SshManagerError::ChannelOpen(format!(
                "no se pudo abrir el canal de reenvío a {target_host}:{target_port}: {error}"
            ))
        })?;
    let mut ssh = channel.into_stream();
    copy_bidirectional(&mut tcp, &mut ssh).await.map_err(|error| {
        SshManagerError::Io(format!("el túnel de reenvío se interrumpió: {error}"))
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use arka_application::{HostRepository, RepositoryError, SecretError, SecretStore};
    use arka_domain::{HostId, NewHost};
    use chrono::Utc;

    use super::*;
    use crate::ssh_manager::RepositoryAuthResolver;

    struct MemoryHosts(Mutex<HashMap<HostId, Host>>);

    impl HostRepository for MemoryHosts {
        fn save(&self, host: &Host) -> Result<(), RepositoryError> {
            lock(&self.0).insert(host.id(), host.clone());
            Ok(())
        }

        fn find_by_id(&self, id: HostId) -> Result<Option<Host>, RepositoryError> {
            Ok(lock(&self.0).get(&id).cloned())
        }

        fn list(&self) -> Result<Vec<Host>, RepositoryError> {
            Ok(lock(&self.0).values().cloned().collect())
        }

        fn delete(&self, id: HostId) -> Result<(), RepositoryError> {
            lock(&self.0).remove(&id);
            Ok(())
        }
    }

    struct EmptySecrets;

    impl SecretStore for EmptySecrets {
        fn set_password(&self, _host: HostId, _password: &str) -> Result<(), SecretError> {
            Ok(())
        }

        fn get_password(&self, _host: HostId) -> Result<Option<String>, SecretError> {
            Ok(None)
        }

        fn delete_password(&self, _host: HostId) -> Result<(), SecretError> {
            Ok(())
        }
    }

    fn forwarder() -> RusshPortForwarder {
        let resolver = Arc::new(RepositoryAuthResolver::new(
            Arc::new(MemoryHosts(Mutex::new(HashMap::new()))),
            Arc::new(EmptySecrets),
        ));
        let manager = Arc::new(
            RusshConnectionManager::new(resolver).expect("el runtime del gestor debe arrancar"),
        );
        RusshPortForwarder::new(manager)
    }

    fn host() -> Host {
        Host::create(
            HostId::new(),
            NewHost {
                name: "Servidor de pruebas".to_string(),
                hostname: "srv.example.com".to_string(),
                port: Some(2222),
                username: "deploy".to_string(),
                auth: AuthMethod::Agent,
                tags: vec![],
                group: None,
                jump_host_id: None,
                shell_enabled: true,
            },
            Utc::now(),
        )
        .expect("host de prueba válido")
    }

    #[test]
    fn remote_forwarding_is_reported_as_unsupported() {
        let rule = ForwardRule::Remote {
            bind: "127.0.0.1".to_string(),
            bind_port: 8080,
            target_host: "127.0.0.1".to_string(),
            target_port: 3000,
        };

        let error =
            forwarder().start(&host(), rule).expect_err("el reenvío remoto no está soportado");

        assert!(
            matches!(error, ForwardError::Unsupported(ref reason) if reason.contains("remoto")),
            "error inesperado: {error:?}"
        );
    }

    #[test]
    fn stopping_an_unknown_handle_reports_not_found() {
        let error =
            forwarder().stop(ForwardHandle::new(ForwardId::new(42))).expect_err("no existe");

        assert_eq!(error, ForwardError::NotFound(ForwardId::new(42)));
    }

    #[test]
    fn validation_runs_before_binding_a_socket() {
        let rule = ForwardRule::Local {
            bind: "0.0.0.0".to_string(),
            bind_port: 8080,
            target_host: "db.internal".to_string(),
            target_port: 5432,
        };

        let error = forwarder().start(&host(), rule).expect_err("0.0.0.0 no es loopback");

        assert!(
            matches!(error, ForwardError::InvalidRule(ref reason) if reason.contains("loopback")),
            "error inesperado: {error:?}"
        );
    }

    #[test]
    fn a_fresh_forwarder_has_no_active_rules() {
        assert!(forwarder().list().is_empty());
    }
}

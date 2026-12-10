//! Local and remote TCP port forwarding over the shared `russh` transport
//! (ARK-110).
//!
//! A local rule (`ssh -L`) binds a `std::net::TcpListener` on a loopback
//! address and runs a single worker thread. That thread enters the connection
//! manager with [`RusshConnectionManager::with_session`], so every accepted
//! connection opens a `direct-tcpip` channel on the transport the terminal and
//! metrics already own (ADR 0007).
//!
//! A remote rule (`ssh -R`) asks the server to listen through `tcpip_forward`
//! and registers a route in the client handler. When the server opens a
//! `forwarded-tcpip` channel for that endpoint, the handler delivers it to the
//! rule's worker, which connects to the local target. The remote bind address
//! defaults to `127.0.0.1`; exposing it publicly requires an explicit address in
//! the rule.
//!
//! Stopping a rule releases its route, asks the server to stop listening
//! (`cancel_tcpip_forward`), drops the listener, asks the worker to exit through
//! an atomic flag and joins it; live tunnels are aborted when the loop ends.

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
use tokio::{io::copy_bidirectional, net::TcpStream, sync::mpsc::UnboundedReceiver};

use crate::{
    ssh::{forward_routes, ClientSession, ForwardRouteKey, ForwardedChannel},
    ssh_manager::RusshConnectionManager,
};

/// How often an idle accept loop checks the shutdown flag. The listener is
/// non-blocking, so shutdown never waits on a dead peer.
const ACCEPT_IDLE: Duration = Duration::from_millis(50);

/// Loopback address used when a remote rule does not set one explicitly.
const DEFAULT_REMOTE_BIND: &str = "127.0.0.1";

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

/// Normalizes a remote rule before validation.
///
/// A blank bind means "listen on loopback on the server"; exposing a remote
/// forward publicly requires an explicit address. Local rules keep whatever the
/// caller chose and are validated as loopback-only.
fn normalize_rule(rule: ForwardRule) -> ForwardRule {
    match rule {
        ForwardRule::Remote { bind, bind_port, target_host, target_port } => {
            let bind = bind.trim();
            ForwardRule::Remote {
                bind: if bind.is_empty() {
                    DEFAULT_REMOTE_BIND.to_owned()
                } else {
                    bind.to_owned()
                },
                bind_port,
                target_host,
                target_port,
            }
        }
        other => other,
    }
}

/// Joins a worker thread, mapping a panic to a Spanish backend error.
fn join_worker(thread: Option<JoinHandle<()>>) -> Result<(), ForwardError> {
    if let Some(thread) = thread {
        if thread.join().is_err() {
            return Err(ForwardError::Backend(
                "el hilo de reenvío terminó de forma inesperada".to_owned(),
            ));
        }
    }
    Ok(())
}

/// One worker per rule plus the state needed to stop it cleanly.
struct RuleControl {
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    remote: Option<RemoteControl>,
}

/// Extra state owned by a remote rule: the live session that asked the server
/// to listen, the route registered in the client handler and the bind endpoint
/// needed by `cancel_tcpip_forward`.
struct RemoteControl {
    session: Arc<ClientSession>,
    key: SshConnectionKey,
    route: ForwardRouteKey,
    bind: String,
    bind_port: u16,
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

    /// Registers a remote rule locally, asks the server to listen and spawns the
    /// worker that pumps server-initiated channels into the local target.
    fn start_remote(&self, host: &Host, rule: &ForwardRule) -> Result<ForwardHandle, ForwardError> {
        let key = connection_key(host);
        let route = ForwardRouteKey::new(
            host.hostname(),
            host.port(),
            rule.bind(),
            rule.bind_port(),
        );
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let routes = forward_routes();
        if !routes.register(route.clone(), sender) {
            return Err(ForwardError::Backend(format!(
                "ya existe un reenvío remoto para {}:{} en este servidor",
                rule.bind(),
                rule.bind_port()
            )));
        }

        let bind = rule.bind().to_owned();
        let forward_bind = bind.clone();
        let requested = u32::from(rule.bind_port());
        let listen = self
            .manager
            .with_session(&key, move |session| {
                Box::pin(async move {
                    let port = session
                        .tcpip_forward(forward_bind.clone(), requested)
                        .await
                        .map_err(|error| {
                            SshManagerError::ChannelOpen(format!(
                                "el servidor rechazó el reenvío remoto {forward_bind}:{requested}: {error}"
                            ))
                        })?;
                    Ok((session, port))
                })
            })
            .map_err(|error| {
                routes.unregister(&route);
                ForwardError::Backend(format!("no se pudo abrir el reenvío remoto: {error}"))
            })?;
        if listen.1 != requested {
            routes.unregister(&route);
            return Err(ForwardError::Backend(format!(
                "el servidor asignó el puerto {} en lugar de {requested} para el reenvío remoto",
                listen.1
            )));
        }
        let session = listen.0;

        let id = ForwardId::new(self.next_id.fetch_add(1, Ordering::Relaxed).saturating_add(1));
        let handle = ForwardHandle::new(id);
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let manager = Arc::clone(&self.manager);
        let worker_key = key.clone();
        let target_host = rule.target_host().to_owned();
        let target_port = rule.target_port();
        let thread = std::thread::Builder::new()
            .name(format!("arka-forward-{id}"))
            .spawn(move || {
                let _ = manager.with_session(&worker_key, move |_session| {
                    Box::pin(run_remote_loop(receiver, target_host, target_port, flag))
                });
            })
            .map_err(|error| {
                routes.unregister(&route);
                let _ = self.manager.with_session(&key, {
                    let bind = bind.clone();
                    move |session| {
                        Box::pin(async move {
                            session
                                .cancel_tcpip_forward(bind, requested)
                                .await
                                .map_err(|error| {
                                    SshManagerError::ChannelOpen(format!(
                                        "no se pudo cancelar el reenvío remoto: {error}"
                                    ))
                                })
                        })
                    }
                });
                ForwardError::Backend(format!(
                    "no se pudo lanzar el hilo de reenvío remoto: {error}"
                ))
            })?;

        let mut inner = lock(&self.inner);
        inner.forwards.push(ActiveForward { handle, host_id: host.id(), rule: rule.clone() });
        inner.controls.insert(
            id,
            RuleControl {
                shutdown,
                thread: Some(thread),
                remote: Some(RemoteControl { session, key, route, bind, bind_port: rule.bind_port() }),
            },
        );
        Ok(handle)
    }
}

impl PortForwarder for RusshPortForwarder {
    fn start(&self, host: &Host, rule: ForwardRule) -> Result<ForwardHandle, ForwardError> {
        let rule = normalize_rule(rule);
        validate_forward_rule(&rule)?;

        match &rule {
            ForwardRule::Local { bind, bind_port, target_host, target_port } => {
                let listener = TcpListener::bind((bind.as_str(), *bind_port)).map_err(|error| {
                    ForwardError::Backend(format!(
                        "no se pudo escuchar en {bind}:{bind_port}: {error}"
                    ))
                })?;
                listener.set_nonblocking(true).map_err(|error| {
                    ForwardError::Backend(format!(
                        "no se pudo preparar el listener de reenvío: {error}"
                    ))
                })?;

                let key = connection_key(host);
                // Pre-warm the shared transport so authentication or connection
                // failures are reported by `start` instead of silently killing
                // the worker.
                self.manager
                    .with_session(&key, |_session| {
                        Box::pin(async { Ok::<(), SshManagerError>(()) })
                    })
                    .map_err(|error| {
                        ForwardError::Backend(format!(
                            "no se pudo abrir el transporte SSH: {error}"
                        ))
                    })?;

                let id = ForwardId::new(
                    self.next_id.fetch_add(1, Ordering::Relaxed).saturating_add(1),
                );
                let handle = ForwardHandle::new(id);
                let shutdown = Arc::new(AtomicBool::new(false));
                let flag = Arc::clone(&shutdown);
                let manager = Arc::clone(&self.manager);
                let target_host = target_host.clone();
                let target_port = *target_port;
                let thread = std::thread::Builder::new()
                    .name(format!("arka-forward-{id}"))
                    .spawn(move || {
                        let _ = manager.with_session(&key, move |session| {
                            Box::pin(run_forward_loop(
                                session,
                                listener,
                                target_host,
                                target_port,
                                flag,
                            ))
                        });
                    })
                    .map_err(|error| {
                        ForwardError::Backend(format!(
                            "no se pudo lanzar el hilo de reenvío: {error}"
                        ))
                    })?;

                let mut inner = lock(&self.inner);
                inner.forwards.push(ActiveForward {
                    handle,
                    host_id: host.id(),
                    rule: rule.clone(),
                });
                inner
                    .controls
                    .insert(id, RuleControl { shutdown, thread: Some(thread), remote: None });
                Ok(handle)
            }
            ForwardRule::Remote { .. } => self.start_remote(host, &rule),
        }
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
        if let Some(remote) = control.remote {
            // Release the route first so no new channel can be delivered while
            // the server is told to stop listening.
            forward_routes().unregister(&remote.route);
            if !remote.session.is_closed() {
                let bind = remote.bind.clone();
                let port = u32::from(remote.bind_port);
                // Best effort: a server that already forgot the forward must not
                // prevent the rule from being removed and its thread joined.
                let _ = self.manager.with_session(&remote.key, move |session| {
                    Box::pin(async move {
                        session.cancel_tcpip_forward(bind, port).await.map_err(|error| {
                            SshManagerError::ChannelOpen(format!(
                                "no se pudo cancelar el reenvío remoto: {error}"
                            ))
                        })
                    })
                });
            }
        }
        join_worker(control.thread)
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

/// Drains server-initiated forwarded channels until the route is released.
///
/// Each channel is served on its own task so one slow local target never blocks
/// the next incoming connection. When the route is dropped (`incoming` closes)
/// or `shutdown` is set, live tunnels are aborted and the loop returns.
async fn run_remote_loop(
    mut incoming: UnboundedReceiver<ForwardedChannel>,
    target_host: String,
    target_port: u16,
    shutdown: Arc<AtomicBool>,
) -> Result<(), SshManagerError> {
    let mut connections: Vec<tokio::task::JoinHandle<()>> = Vec::new();

    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        tokio::select! {
            received = incoming.recv() => match received {
                Some(forwarded) => {
                    let target_host = target_host.clone();
                    connections.push(tokio::spawn(async move {
                        let _ = pump_forwarded_channel(forwarded.channel, target_host, target_port)
                            .await;
                    }));
                }
                None => break,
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

/// Connects a server-initiated channel to the local target and pumps both ways.
async fn pump_forwarded_channel(
    channel: russh::Channel<russh::client::Msg>,
    target_host: String,
    target_port: u16,
) -> Result<(), SshManagerError> {
    let mut target = TcpStream::connect((target_host.as_str(), target_port)).await.map_err(|error| {
        SshManagerError::Io(format!(
            "no se pudo conectar al destino local {target_host}:{target_port}: {error}"
        ))
    })?;
    let mut ssh = channel.into_stream();
    copy_bidirectional(&mut ssh, &mut target).await.map_err(|error| {
        SshManagerError::Io(format!(
            "el túnel remoto a {target_host}:{target_port} se interrumpió: {error}"
        ))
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
    fn remote_forwarding_attempts_the_server_and_reports_backend_errors() {
        let rule = ForwardRule::Remote {
            bind: "127.0.0.1".to_string(),
            bind_port: 8080,
            target_host: "127.0.0.1".to_string(),
            target_port: 3000,
        };

        let error =
            forwarder().start(&host(), rule).expect_err("sin transporte SSH no puede escuchar");

        assert!(
            matches!(error, ForwardError::Backend(_)),
            "el -R debe intentarse y fallar en el backend: {error:?}"
        );
    }

    #[test]
    fn remote_rule_defaults_to_loopback_when_bind_is_empty() {
        let normalized = normalize_rule(ForwardRule::Remote {
            bind: "   ".to_string(),
            bind_port: 8080,
            target_host: "127.0.0.1".to_string(),
            target_port: 3000,
        });
        assert_eq!(normalized.bind(), DEFAULT_REMOTE_BIND);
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

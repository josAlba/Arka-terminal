//! Concrete `SshConnectionManager` built on top of `russh` (ADR 0007).
//!
//! * [`RepositoryAuthResolver`] turns the secret-free [`SshConnectionKey`] back
//!   into [`RemoteAuth`] material by loading the host and reading the password
//!   from the [`SecretStore`]. The application port never carries secrets.
//! * [`RusshConnectionManager`] owns one `russh::client::Handle` per key, opens
//!   independent shell/exec channels over it and publishes transport health to
//!   its subscribers.
//!
//! Everything that touches the network runs on the adapter's dedicated tokio
//! runtime. `open_channel` only registers state and returns; the egui thread
//! never blocks on a handshake, authentication or channel open.
//!
//! Each live transport has exactly one keepalive owner: the first channel that
//! obtains a session claims the [`Transport`] keepalive slot with an atomic flag
//! and spawns the pinger; later channels reuse it. A failed keepalive publishes
//! `Failed` and removes the transport, so the next `open_channel` reconnects.
//! The full bounded, jittered reconnect state machine (with `Reconnecting`) is
//! wave 7 of ADR 0007; end-to-end keepalive coverage needs ARK-901.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};

use arka_application::{
    HostRepository, RemoteAuth, SecretStore, SshChannelEvent, SshChannelId, SshChannelRequest,
    SshConnectionKey, SshConnectionManager, SshManagerError, SshTransportState,
};
use arka_domain::AuthMethod;
use russh::ChannelMsg;
use tokio::sync::{
    mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender},
    Mutex as AsyncMutex,
};

use crate::ssh::{self, ClientSession};

/// Locks a `std::sync::Mutex` without panicking on poisoning.
///
/// A poisoned mutex only means another thread panicked while holding it; the
/// maps here are plain data and remain usable, so recovering is safer than
/// unwrapping in production.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Resolves the authentication material for a connection key from repositories.
///
/// The key carries no secret: this resolver reloads the host, checks that the
/// endpoint still matches the key and maps the host's `AuthMethod` to
/// [`RemoteAuth`]. When the host changed, or no password is stored, resolution
/// fails instead of authenticating against a stale endpoint.
pub struct RepositoryAuthResolver {
    hosts: Arc<dyn HostRepository>,
    secrets: Arc<dyn SecretStore>,
}

impl RepositoryAuthResolver {
    #[must_use]
    pub fn new(hosts: Arc<dyn HostRepository>, secrets: Arc<dyn SecretStore>) -> Self {
        Self { hosts, secrets }
    }

    /// Resolves the auth material for `key`.
    ///
    /// # Errors
    ///
    /// * [`SshManagerError::AuthRejected`] when a password host has no stored
    ///   password (the server would reject an empty credential).
    /// * [`SshManagerError::Unavailable`] when the host no longer exists, its
    ///   endpoint changed, or the repository/secret store failed.
    pub fn resolve(&self, key: &SshConnectionKey) -> Result<RemoteAuth, SshManagerError> {
        let host = self
            .hosts
            .find_by_id(key.host_id)
            .map_err(|_| SshManagerError::Unavailable)?
            .ok_or(SshManagerError::Unavailable)?;

        if host.hostname() != key.hostname
            || host.port() != key.port
            || host.username() != key.username
        {
            return Err(SshManagerError::Unavailable);
        }

        match host.auth() {
            AuthMethod::Password => match self
                .secrets
                .get_password(key.host_id)
                .map_err(|_| SshManagerError::Unavailable)?
            {
                Some(password) => Ok(RemoteAuth::Password(password)),
                None => Err(SshManagerError::AuthRejected),
            },
            AuthMethod::PrivateKey { path } => {
                Ok(RemoteAuth::PrivateKey { path: PathBuf::from(path) })
            }
            AuthMethod::Agent => Ok(RemoteAuth::Agent),
        }
    }
}

/// Default interval between SSH keepalives, as agreed in ADR 0007.
const DEFAULT_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);

/// One live SSH transport. Every channel shares the same handle through `Arc`.
struct Transport {
    key: SshConnectionKey,
    /// Serializes "ensure a handle" so concurrent channels never handshake
    /// twice for the same key.
    session: AsyncMutex<Option<Arc<ClientSession>>>,
    /// Guarantees a single keepalive owner per transport.
    keepalive_started: AtomicBool,
}

impl Transport {
    fn new(key: SshConnectionKey) -> Self {
        Self { key, session: AsyncMutex::new(None), keepalive_started: AtomicBool::new(false) }
    }

    /// Claims the keepalive owner slot. Only the first caller wins.
    fn claim_keepalive(&self) -> bool {
        !self.keepalive_started.swap(true, Ordering::AcqRel)
    }

    /// Releases the slot when the keepalive task stops, so a later session on
    /// the same transport can start a fresh owner.
    fn release_keepalive(&self) {
        self.keepalive_started.store(false, Ordering::Release);
    }
}

/// Keepalive tick decision: ping while the transport is alive.
const fn should_keepalive(session_closed: bool) -> bool {
    !session_closed
}

/// Failure state published when a keepalive cannot be sent.
fn keepalive_failure_state(error: &russh::Error) -> SshTransportState {
    SshTransportState::Failed(format!("se perdió el transporte SSH durante el keepalive: {error}"))
}

/// Input consumed by the task that pumps one channel.
enum ChannelInput {
    Data(Vec<u8>),
    Resize(u16, u16),
    Close,
}

/// Registry entry for an open channel.
struct ChannelHandle {
    input: UnboundedSender<ChannelInput>,
    is_shell: bool,
}

/// State shared with the spawned channel tasks.
struct ManagerInner {
    resolver: Arc<RepositoryAuthResolver>,
    transports: Mutex<HashMap<SshConnectionKey, Arc<Transport>>>,
    channels: Mutex<HashMap<SshChannelId, ChannelHandle>>,
    next_channel: AtomicU64,
    states: Mutex<HashMap<SshConnectionKey, SshTransportState>>,
    subscribers: Mutex<Vec<Sender<(SshConnectionKey, SshTransportState)>>>,
    keepalive_interval: Duration,
}

impl ManagerInner {
    fn new(resolver: Arc<RepositoryAuthResolver>, keepalive_interval: Duration) -> Self {
        Self {
            resolver,
            transports: Mutex::new(HashMap::new()),
            channels: Mutex::new(HashMap::new()),
            next_channel: AtomicU64::new(0),
            states: Mutex::new(HashMap::new()),
            subscribers: Mutex::new(Vec::new()),
            keepalive_interval,
        }
    }

    /// Returns the transport for `key`, creating the entry on demand.
    fn transport_entry(&self, key: &SshConnectionKey) -> Arc<Transport> {
        let mut transports = lock(&self.transports);
        Arc::clone(
            transports.entry(key.clone()).or_insert_with(|| Arc::new(Transport::new(key.clone()))),
        )
    }

    /// Ensures there is a live, authenticated handle for `transport`.
    ///
    /// The first caller performs the handshake; concurrent callers wait on the
    /// same async mutex and then reuse the handle.
    async fn ensure_session(
        &self,
        transport: &Arc<Transport>,
    ) -> Result<Arc<ClientSession>, SshManagerError> {
        let mut slot = transport.session.lock().await;
        if let Some(session) = slot.as_ref() {
            if !session.is_closed() {
                return Ok(Arc::clone(session));
            }
        }
        *slot = None;

        let key = &transport.key;
        let auth = self.resolver.resolve(key).inspect_err(|error| {
            self.publish(key, SshTransportState::Failed(error.to_string()));
        })?;

        let session =
            ssh::connect(&key.hostname, key.port, &key.username, &auth).await.map_err(|error| {
                let message = format!("{error:#}");
                self.publish(key, SshTransportState::Failed(message.clone()));
                SshManagerError::TransportLost(message)
            })?;

        let session = Arc::new(session);
        *slot = Some(Arc::clone(&session));
        self.publish(key, SshTransportState::Connected);

        Ok(session)
    }

    fn publish(&self, key: &SshConnectionKey, state: SshTransportState) {
        lock(&self.states).insert(key.clone(), state.clone());
        let mut subscribers = lock(&self.subscribers);
        subscribers.retain(|sender| sender.send((key.clone(), state.clone())).is_ok());
    }

    /// Drops a transport whose handle died and tells every subscriber.
    ///
    /// TODO(ADR 0007 wave 7): replace this teardown with the bounded, jittered
    /// reconnect state machine (`Reconnecting`). There is no automatic
    /// reconnect yet: the next `open_channel` for the key starts a fresh
    /// transport.
    fn invalidate_transport(&self, transport: &Arc<Transport>) {
        self.remove_transport(transport);
        self.publish(&transport.key, SshTransportState::Disconnected);
    }

    /// Removes `transport` from the registry if it is still the registered one.
    ///
    /// Channel tasks for an already-replaced transport must not evict the newer
    /// one, hence the pointer check.
    fn remove_transport(&self, transport: &Arc<Transport>) {
        let mut transports = lock(&self.transports);
        let stale =
            transports.get(&transport.key).is_some_and(|current| Arc::ptr_eq(current, transport));
        if stale {
            transports.remove(&transport.key);
        }
    }

    /// The keepalive owner failed: publish a Spanish failure and invalidate the
    /// transport so the next `open_channel` reconnects.
    fn fail_keepalive(&self, transport: &Arc<Transport>, error: &russh::Error) {
        self.remove_transport(transport);
        self.publish(&transport.key, keepalive_failure_state(error));
    }

    /// A channel task ended: only a dead handle invalidates the transport.
    fn note_channel_end(&self, transport: &Arc<Transport>, session: &ClientSession) {
        if session.is_closed() {
            self.invalidate_transport(transport);
        }
    }

    fn remove_channel(&self, channel: SshChannelId) {
        lock(&self.channels).remove(&channel);
    }
}

/// Multiplexed SSH connection manager backed by `russh`.
///
/// One runtime, one `russh` handle per [`SshConnectionKey`] and an independent
/// task per channel. Channel failures stay local to the channel.
pub struct RusshConnectionManager {
    runtime: tokio::runtime::Runtime,
    inner: Arc<ManagerInner>,
}

impl RusshConnectionManager {
    /// Builds the manager and its dedicated tokio runtime with a 30 s
    /// keepalive interval.
    ///
    /// # Errors
    ///
    /// Returns the runtime build error when the worker threads cannot start.
    pub fn new(resolver: Arc<RepositoryAuthResolver>) -> std::io::Result<Self> {
        Self::build(resolver, DEFAULT_KEEPALIVE_INTERVAL)
    }

    /// Builds the manager with a custom keepalive interval.
    ///
    /// Used by tests (which cannot wait 30 s) and by future configuration. The
    /// interval must be greater than zero; the default constructor keeps the
    /// 30 s agreed in ADR 0007.
    ///
    /// # Errors
    ///
    /// Returns the runtime build error when the worker threads cannot start.
    pub fn with_keepalive_interval(
        resolver: Arc<RepositoryAuthResolver>,
        interval: Duration,
    ) -> std::io::Result<Self> {
        Self::build(resolver, interval)
    }

    fn build(
        resolver: Arc<RepositoryAuthResolver>,
        keepalive_interval: Duration,
    ) -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("arka-ssh-manager")
            .build()?;
        Ok(Self { runtime, inner: Arc::new(ManagerInner::new(resolver, keepalive_interval)) })
    }
}

impl SshConnectionManager for RusshConnectionManager {
    fn open_channel(
        &self,
        key: &SshConnectionKey,
        request: SshChannelRequest,
    ) -> Result<(SshChannelId, Receiver<SshChannelEvent>), SshManagerError> {
        let id = SshChannelId::new(
            self.inner.next_channel.fetch_add(1, Ordering::Relaxed).saturating_add(1),
        );
        let is_shell = matches!(request, SshChannelRequest::Shell { .. });

        let (events_tx, events_rx) = mpsc::channel();
        let (input_tx, input_rx) = unbounded_channel();

        let transport = self.inner.transport_entry(key);
        lock(&self.inner.channels).insert(id, ChannelHandle { input: input_tx, is_shell });

        let inner = Arc::clone(&self.inner);
        self.runtime.spawn(async move {
            run_channel(inner, transport, id, request, input_rx, events_tx).await;
        });

        Ok((id, events_rx))
    }

    fn write(&self, channel: SshChannelId, data: &[u8]) -> Result<(), SshManagerError> {
        let input = lock(&self.inner.channels)
            .get(&channel)
            .map(|handle| handle.input.clone())
            .ok_or(SshManagerError::ChannelClosed(channel))?;

        input
            .send(ChannelInput::Data(data.to_vec()))
            .map_err(|_| SshManagerError::ChannelClosed(channel))
    }

    fn resize(&self, channel: SshChannelId, cols: u16, rows: u16) -> Result<(), SshManagerError> {
        let input = {
            let channels = lock(&self.inner.channels);
            let handle = channels.get(&channel).ok_or(SshManagerError::ChannelClosed(channel))?;
            if !handle.is_shell {
                // Exec channels have no PTY: resizing is a documented no-op.
                return Ok(());
            }
            handle.input.clone()
        };

        input
            .send(ChannelInput::Resize(cols.max(1), rows.max(1)))
            .map_err(|_| SshManagerError::ChannelClosed(channel))
    }

    fn close_channel(&self, channel: SshChannelId) -> Result<(), SshManagerError> {
        let handle = lock(&self.inner.channels)
            .remove(&channel)
            .ok_or(SshManagerError::ChannelClosed(channel))?;
        let _ = handle.input.send(ChannelInput::Close);
        Ok(())
    }

    fn transport_state(&self, key: &SshConnectionKey) -> Option<SshTransportState> {
        lock(&self.inner.states).get(key).cloned()
    }

    fn subscribe_transport(&self) -> Receiver<(SshConnectionKey, SshTransportState)> {
        let (tx, rx) = mpsc::channel();
        lock(&self.inner.subscribers).push(tx);
        rx
    }
}

/// Opens or starts the transport, opens the channel and pumps it until it ends.
async fn run_channel(
    inner: Arc<ManagerInner>,
    transport: Arc<Transport>,
    id: SshChannelId,
    request: SshChannelRequest,
    mut input: UnboundedReceiver<ChannelInput>,
    events: Sender<SshChannelEvent>,
) {
    let session = match inner.ensure_session(&transport).await {
        Ok(session) => session,
        Err(error) => {
            let _ = events.send(SshChannelEvent::Error(error.to_string()));
            let _ = events.send(SshChannelEvent::Eof);
            inner.remove_channel(id);
            return;
        }
    };

    // Exactly one keepalive owner per transport, not per channel.
    spawn_keepalive(&inner, &transport, Arc::clone(&session));

    let mut channel = match session.channel_open_session().await {
        Ok(channel) => channel,
        Err(error) => {
            let _ = events
                .send(SshChannelEvent::Error(format!("no se pudo abrir el canal SSH: {error}")));
            let _ = events.send(SshChannelEvent::Eof);
            inner.note_channel_end(&transport, &session);
            inner.remove_channel(id);
            return;
        }
    };

    if let Err(message) = setup_channel(&channel, &request).await {
        let _ = events.send(SshChannelEvent::Error(message));
        let _ = events.send(SshChannelEvent::Eof);
        let _ = channel.close().await;
        inner.remove_channel(id);
        return;
    }

    if events.send(SshChannelEvent::Connected).is_err() {
        let _ = channel.close().await;
        inner.remove_channel(id);
        return;
    }

    let is_shell = matches!(request, SshChannelRequest::Shell { .. });
    loop {
        tokio::select! {
            message = channel.wait() => match message {
                Some(ChannelMsg::Data { data }) => {
                    if events.send(SshChannelEvent::Data(data.to_vec())).is_err() {
                        break;
                    }
                }
                Some(ChannelMsg::ExtendedData { data, .. }) => {
                    if events.send(SshChannelEvent::Data(data.to_vec())).is_err() {
                        break;
                    }
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    if events.send(SshChannelEvent::ExitStatus(exit_status)).is_err() {
                        break;
                    }
                }
                Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                _ => {}
            },
            incoming = input.recv() => match incoming {
                Some(ChannelInput::Data(data)) => {
                    if let Err(error) = channel.data(&data[..]).await {
                        let _ = events.send(SshChannelEvent::Error(format!(
                            "fallo al escribir en el canal SSH: {error}"
                        )));
                        break;
                    }
                }
                Some(ChannelInput::Resize(cols, rows)) if is_shell => {
                    if let Err(error) = channel
                        .window_change(u32::from(cols), u32::from(rows), 0, 0)
                        .await
                    {
                        let _ = events.send(SshChannelEvent::Error(format!(
                            "fallo al redimensionar el canal SSH: {error}"
                        )));
                        break;
                    }
                }
                Some(ChannelInput::Resize(..)) => {}
                Some(ChannelInput::Close) | None => {
                    let _ = channel.eof().await;
                    break;
                }
            },
        }
    }

    let _ = events.send(SshChannelEvent::Eof);
    let _ = channel.close().await;
    inner.note_channel_end(&transport, &session);
    inner.remove_channel(id);
}

/// Claims and spawns the single keepalive owner for `transport`, if free.
///
/// The first channel that obtains a session wins the atomic claim; later
/// channels (and reuses of the same session) are no-ops. The task runs on the
/// manager runtime, never on the UI thread.
///
/// There is a narrow window when a session is replaced while the previous
/// owner still sleeps: the claim defers the new owner until the old task exits,
/// and the next `open_channel` restarts it. The full ownership state machine
/// arrives with reconnect (ADR 0007 wave 7).
fn spawn_keepalive(
    inner: &Arc<ManagerInner>,
    transport: &Arc<Transport>,
    session: Arc<ClientSession>,
) {
    if !transport.claim_keepalive() {
        return;
    }

    let inner = Arc::clone(inner);
    let transport = Arc::clone(transport);
    tokio::spawn(async move {
        run_keepalive(inner, transport, session).await;
    });
}

/// Keepalive owner loop for one transport.
///
/// Sleeps the configured interval, stops when the handle is already closed and
/// otherwise sends `keepalive(want_reply = true)`. A failed send publishes
/// `Failed`, invalidates the transport (so the next `open_channel` reconnects)
/// and stops the task. Channel tasks are untouched: the failure is scoped to
/// the transport.
///
/// End-to-end keepalive against a real server needs ARK-901.
async fn run_keepalive(
    inner: Arc<ManagerInner>,
    transport: Arc<Transport>,
    session: Arc<ClientSession>,
) {
    let interval = inner.keepalive_interval;
    loop {
        tokio::time::sleep(interval).await;
        if !should_keepalive(session.is_closed()) {
            break;
        }
        if let Err(error) = session.send_keepalive(true).await {
            inner.fail_keepalive(&transport, &error);
            break;
        }
    }
    transport.release_keepalive();
}

/// Requests the PTY + shell or the exec command on a freshly opened channel.
async fn setup_channel(
    channel: &russh::Channel<russh::client::Msg>,
    request: &SshChannelRequest,
) -> Result<(), String> {
    match request {
        SshChannelRequest::Shell { cols, rows } => {
            channel
                .request_pty(
                    false,
                    "xterm-256color",
                    u32::from((*cols).max(1)),
                    u32::from((*rows).max(1)),
                    0,
                    0,
                    &[],
                )
                .await
                .map_err(|error| format!("no se pudo solicitar el PTY: {error}"))?;
            channel
                .request_shell(true)
                .await
                .map_err(|error| format!("no se pudo iniciar el shell remoto: {error}"))?;
        }
        SshChannelRequest::Exec { command } => {
            channel
                .exec(true, command.as_str())
                .await
                .map_err(|error| format!("no se pudo ejecutar el comando remoto: {error}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::Mutex,
        time::{Duration, Instant},
    };

    use arka_application::{HostRepository, RepositoryError, SecretError, SecretStore};
    use arka_domain::{AuthMethod, Host, HostId, NewHost};
    use chrono::Utc;

    use super::*;
    use arka_application::SshAuthKind;

    struct MemoryHosts(Mutex<HashMap<HostId, Host>>);

    impl MemoryHosts {
        fn with(host: Host) -> Self {
            let mut hosts = HashMap::new();
            hosts.insert(host.id(), host);
            Self(Mutex::new(hosts))
        }
    }

    impl HostRepository for MemoryHosts {
        fn save(&self, host: &Host) -> Result<(), RepositoryError> {
            self.0.lock().unwrap().insert(host.id(), host.clone());
            Ok(())
        }

        fn find_by_id(&self, id: HostId) -> Result<Option<Host>, RepositoryError> {
            Ok(self.0.lock().unwrap().get(&id).cloned())
        }

        fn list(&self) -> Result<Vec<Host>, RepositoryError> {
            Ok(self.0.lock().unwrap().values().cloned().collect())
        }

        fn delete(&self, id: HostId) -> Result<(), RepositoryError> {
            self.0.lock().unwrap().remove(&id);
            Ok(())
        }
    }

    struct MemorySecrets(Mutex<HashMap<HostId, String>>);

    impl MemorySecrets {
        fn empty() -> Self {
            Self(Mutex::new(HashMap::new()))
        }

        fn with(host: HostId, password: &str) -> Self {
            let mut secrets = HashMap::new();
            secrets.insert(host, password.to_string());
            Self(Mutex::new(secrets))
        }
    }

    impl SecretStore for MemorySecrets {
        fn set_password(&self, host: HostId, password: &str) -> Result<(), SecretError> {
            self.0.lock().unwrap().insert(host, password.to_string());
            Ok(())
        }

        fn get_password(&self, host: HostId) -> Result<Option<String>, SecretError> {
            Ok(self.0.lock().unwrap().get(&host).cloned())
        }

        fn delete_password(&self, host: HostId) -> Result<(), SecretError> {
            self.0.lock().unwrap().remove(&host);
            Ok(())
        }
    }

    fn make_host(id: HostId, auth: AuthMethod) -> Host {
        Host::create(
            id,
            NewHost {
                name: "Servidor de pruebas".to_string(),
                hostname: "srv.example.com".to_string(),
                port: Some(2222),
                username: "deploy".to_string(),
                auth,
                tags: vec![],
                group: None,
            },
            Utc::now(),
        )
        .expect("valid host fixture")
    }

    fn resolver(host: Host, secrets: MemorySecrets) -> RepositoryAuthResolver {
        RepositoryAuthResolver::new(Arc::new(MemoryHosts::with(host)), Arc::new(secrets))
    }

    fn key_for(host: &Host, auth_kind: SshAuthKind) -> SshConnectionKey {
        SshConnectionKey {
            host_id: host.id(),
            hostname: host.hostname().to_string(),
            port: host.port(),
            username: host.username().to_string(),
            auth_kind,
        }
    }

    #[test]
    fn resolves_a_stored_password() {
        let host = make_host(HostId::new(), AuthMethod::Password);
        let resolver = resolver(host.clone(), MemorySecrets::with(host.id(), "secreto"));

        assert_eq!(
            resolver.resolve(&key_for(&host, SshAuthKind::Password)),
            Ok(RemoteAuth::Password("secreto".to_string()))
        );
    }

    #[test]
    fn missing_password_is_rejected() {
        let host = make_host(HostId::new(), AuthMethod::Password);
        let resolver = resolver(host.clone(), MemorySecrets::empty());

        assert_eq!(
            resolver.resolve(&key_for(&host, SshAuthKind::Password)),
            Err(SshManagerError::AuthRejected)
        );
    }

    #[test]
    fn resolves_a_private_key_path() {
        let host =
            make_host(HostId::new(), AuthMethod::private_key("~/.ssh/id_ed25519").expect("path"));
        let resolver = resolver(host.clone(), MemorySecrets::empty());

        assert_eq!(
            resolver.resolve(&key_for(&host, SshAuthKind::PrivateKey)),
            Ok(RemoteAuth::PrivateKey { path: PathBuf::from("~/.ssh/id_ed25519") })
        );
    }

    #[test]
    fn resolves_the_agent() {
        let host = make_host(HostId::new(), AuthMethod::Agent);
        let resolver = resolver(host.clone(), MemorySecrets::empty());

        assert_eq!(resolver.resolve(&key_for(&host, SshAuthKind::Agent)), Ok(RemoteAuth::Agent));
    }

    #[test]
    fn rejects_a_key_whose_endpoint_changed() {
        let host = make_host(HostId::new(), AuthMethod::Agent);
        let resolver = resolver(host.clone(), MemorySecrets::empty());
        let mut key = key_for(&host, SshAuthKind::Agent);
        key.hostname = "otro.example.com".to_string();

        assert_eq!(resolver.resolve(&key), Err(SshManagerError::Unavailable));
    }

    #[test]
    fn rejects_a_key_for_a_deleted_host() {
        let host = make_host(HostId::new(), AuthMethod::Agent);
        let resolver = resolver(host.clone(), MemorySecrets::empty());
        let mut key = key_for(&host, SshAuthKind::Agent);
        key.host_id = HostId::new();

        assert_eq!(resolver.resolve(&key), Err(SshManagerError::Unavailable));
    }

    /// Key for a host that refuses connections immediately, so tests never touch
    /// a real SSH server. A password is stored so resolution succeeds and the
    /// adapter actually reaches `ssh::connect`.
    fn unreachable_key() -> (SshConnectionKey, Arc<RepositoryAuthResolver>) {
        let id = HostId::new();
        let host = Host::create(
            id,
            NewHost {
                name: "Inalcanzable".to_string(),
                hostname: "127.0.0.1".to_string(),
                port: Some(1),
                username: "nadie".to_string(),
                auth: AuthMethod::Password,
                tags: vec![],
                group: None,
            },
            Utc::now(),
        )
        .expect("valid host fixture");
        let secrets = MemorySecrets::with(id, "secreto");
        let resolver =
            RepositoryAuthResolver::new(Arc::new(MemoryHosts::with(host)), Arc::new(secrets));
        (
            SshConnectionKey {
                host_id: id,
                hostname: "127.0.0.1".to_string(),
                port: 1,
                username: "nadie".to_string(),
                auth_kind: SshAuthKind::Password,
            },
            Arc::new(resolver),
        )
    }

    #[test]
    fn open_channel_returns_immediately_with_distinct_ids() {
        let (key, resolver) = unreachable_key();
        let manager = RusshConnectionManager::new(resolver).expect("runtime");

        let started = Instant::now();
        let (first, _first_rx) = manager
            .open_channel(&key, SshChannelRequest::Shell { cols: 80, rows: 24 })
            .expect("abrir shell");
        let (second, _second_rx) = manager
            .open_channel(&key, SshChannelRequest::Exec { command: "uptime".to_string() })
            .expect("abrir exec");
        let elapsed = started.elapsed();

        assert_ne!(first, second);
        // The handshake runs on the manager runtime; opening must not wait.
        assert!(elapsed < Duration::from_millis(500), "open_channel bloqueó {elapsed:?}");
    }

    #[test]
    fn unknown_channel_operations_report_channel_closed() {
        let (key, resolver) = unreachable_key();
        let manager = RusshConnectionManager::new(resolver).expect("runtime");
        let unknown = SshChannelId::new(9_999);

        assert_eq!(manager.write(unknown, b"x"), Err(SshManagerError::ChannelClosed(unknown)));
        assert_eq!(manager.resize(unknown, 80, 24), Err(SshManagerError::ChannelClosed(unknown)));
        assert_eq!(manager.close_channel(unknown), Err(SshManagerError::ChannelClosed(unknown)));
        assert_eq!(manager.transport_state(&key), None);
    }

    #[test]
    fn exec_channels_ignore_resize() {
        let (key, resolver) = unreachable_key();
        let manager = RusshConnectionManager::new(resolver).expect("runtime");
        let (exec, _rx) = manager
            .open_channel(&key, SshChannelRequest::Exec { command: "uptime".to_string() })
            .expect("abrir exec");

        assert_eq!(manager.resize(exec, 120, 40), Ok(()));
    }

    #[test]
    fn default_keepalive_interval_is_thirty_seconds() {
        let (_key, resolver) = unreachable_key();
        let manager = RusshConnectionManager::new(resolver).expect("runtime");

        assert_eq!(manager.inner.keepalive_interval, Duration::from_secs(30));
    }

    #[test]
    fn keepalive_interval_is_configurable() {
        let (_key, resolver) = unreachable_key();
        let manager =
            RusshConnectionManager::with_keepalive_interval(resolver, Duration::from_millis(50))
                .expect("runtime");

        assert_eq!(manager.inner.keepalive_interval, Duration::from_millis(50));
    }

    #[test]
    fn keepalive_runs_only_while_the_session_is_open() {
        assert!(should_keepalive(false));
        assert!(!should_keepalive(true));
    }

    #[test]
    fn keepalive_owner_is_claimed_once_per_transport() {
        let (key, _resolver) = unreachable_key();
        let transport = Transport::new(key);

        assert!(transport.claim_keepalive(), "el primer canal debe reclamar el keepalive");
        assert!(!transport.claim_keepalive(), "un segundo canal no debe duplicarlo");

        transport.release_keepalive();
        assert!(transport.claim_keepalive(), "al terminar la tarea se puede reclamar de nuevo");
    }

    #[test]
    fn keepalive_failure_removes_transport_and_publishes_spanish_failure() {
        let (key, resolver) = unreachable_key();
        let manager = RusshConnectionManager::new(resolver).expect("runtime");
        let subscriber = manager.subscribe_transport();
        let transport = manager.inner.transport_entry(&key);

        manager.inner.fail_keepalive(&transport, &russh::Error::SendError);

        let (_key, state) = subscriber
            .recv_timeout(Duration::from_secs(1))
            .expect("el keepalive debe publicar el fallo");
        match state {
            SshTransportState::Failed(message) => {
                assert!(message.contains("keepalive"), "mensaje inesperado: {message}");
                assert!(message.contains("transporte"), "mensaje inesperado: {message}");
            }
            other => panic!("estado inesperado: {other:?}"),
        }
        assert!(
            !lock(&manager.inner.transports).contains_key(&key),
            "el transporte caído debe eliminarse para forzar reconexión"
        );
    }

    #[test]
    fn connect_failure_is_published_to_transport_subscribers() {
        let (key, resolver) = unreachable_key();
        let manager = RusshConnectionManager::new(resolver).expect("runtime");
        let subscriber = manager.subscribe_transport();

        let (_id, _rx) = manager
            .open_channel(&key, SshChannelRequest::Shell { cols: 80, rows: 24 })
            .expect("abrir shell");

        let (_key, state) = subscriber
            .recv_timeout(Duration::from_secs(10))
            .expect("el transporte debe publicar su estado");
        assert!(matches!(state, SshTransportState::Failed(_)), "estado inesperado: {state:?}");
        assert!(matches!(manager.transport_state(&key), Some(SshTransportState::Failed(_))));
    }
}

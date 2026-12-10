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
//! and spawns the pinger; later channels reuse it.
//!
//! When keepalive fails (or a channel notices the handle died) the adapter
//! publishes the immediate failure (`Failed`/`Disconnected`), removes the dead
//! transport and starts **one** reconnect supervisor per key. The supervisor
//! publishes `Reconnecting { attempt, retry_in_ms }`, sleeps in tokio, retries
//! the same auth/connect path, and ends with `Connected` or, once the policy's
//! attempt budget is spent, a Spanish `Failed`.
//!
//! Live channels are **not** replayed: a supervisor restore only brings the
//! transport back; reopening shell/exec channels and showing `Reconnecting` per
//! tab is the next backend/UI task. End-to-end reconnect coverage needs ARK-901.

use std::{
    collections::{hash_map::DefaultHasher, HashMap, HashSet},
    fmt,
    future::Future,
    hash::{Hash, Hasher},
    path::PathBuf,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};

use arka_application::{
    HostRepository, RemoteAuth, SecretStore, SshAuthKind, SshChannelEvent, SshChannelId,
    SshChannelRequest, SshConnectionKey, SshConnectionManager, SshManagerError, SshTransportState,
};
use arka_domain::{
    host::{jump_depth, MAX_JUMP_DEPTH},
    AuthMethod, Host, HostError, HostId,
};
use russh::ChannelMsg;
use tokio::{
    sync::{
        mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender},
        Mutex as AsyncMutex,
    },
    time::error::Elapsed,
};

use crate::{
    auth_prompt::{AuthPrompter, AUTH_PROMPT_TIMEOUT},
    host_key_prompt::HostKeyPrompter,
    ssh::{self, ClientSession},
};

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
        let host = self.find_host(key.host_id)?;

        if host.hostname() != key.hostname
            || host.port() != key.port
            || host.username() != key.username
        {
            return Err(SshManagerError::Unavailable);
        }

        let auth_kind = auth_kind_of(host.auth());
        if auth_kind != key.auth_kind {
            return Err(SshManagerError::Unavailable);
        }

        self.auth_for_host(&host)
    }

    /// Loads a host by id, failing with [`SshManagerError::Unavailable`] when it
    /// does not exist or the repository fails.
    pub fn find_host(&self, id: HostId) -> Result<Host, SshManagerError> {
        self.hosts
            .find_by_id(id)
            .map_err(|_| SshManagerError::Unavailable)?
            .ok_or(SshManagerError::Unavailable)
    }

    /// Best-effort host lookup used to walk the jump chain. A missing host or a
    /// repository failure yields `None`, which the depth validator reports.
    fn lookup_host(&self, id: HostId) -> Option<Host> {
        self.hosts.find_by_id(id).ok().flatten()
    }

    /// Resolves the auth material for an already loaded host.
    ///
    /// Used for every hop of a jump chain: each bastion authenticates with its
    /// own method and its own stored secret.
    pub fn auth_for_host(&self, host: &Host) -> Result<RemoteAuth, SshManagerError> {
        match host.auth() {
            AuthMethod::Password => match self
                .secrets
                .get_password(host.id())
                .map_err(|_| SshManagerError::Unavailable)?
            {
                Some(password) => Ok(RemoteAuth::Password(password.into())),
                None => Err(SshManagerError::AuthRejected),
            },
            AuthMethod::PrivateKey { path } => {
                Ok(RemoteAuth::PrivateKey { path: PathBuf::from(path) })
            }
            AuthMethod::Agent => Ok(RemoteAuth::Agent),
        }
    }
}

/// Maps a host `AuthMethod` to the secret-free [`SshAuthKind`] used in keys.
const fn auth_kind_of(auth: &AuthMethod) -> SshAuthKind {
    match auth {
        AuthMethod::Password => SshAuthKind::Password,
        AuthMethod::PrivateKey { .. } => SshAuthKind::PrivateKey,
        AuthMethod::Agent => SshAuthKind::Agent,
    }
}

/// Spanish error for an invalid jump chain discovered while connecting.
fn jump_chain_error(error: HostError) -> SshManagerError {
    SshManagerError::TransportLost(format!("cadena de jump hosts inválida: {error}"))
}

/// Default interval between SSH keepalives, as agreed in ADR 0007.
const DEFAULT_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);

/// Upper bound for opening one channel over an already authenticated transport.
///
/// A live transport answers a channel open quickly; when it does not, the
/// channel fails with a Spanish error instead of leaving its consumer waiting
/// forever (ARK-010).
const CHANNEL_OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// Default reconnect backoff: 500 ms base, 30 s ceiling, eight attempts.
const DEFAULT_RECONNECT_BASE: Duration = Duration::from_millis(500);
const DEFAULT_RECONNECT_CAP: Duration = Duration::from_secs(30);
const DEFAULT_RECONNECT_ATTEMPTS: u32 = 8;

/// Bounded, jittered backoff used by the reconnect supervisor (ADR 0007).
///
/// The delay grows exponentially from `base`, is capped at `cap` and receives a
/// deterministic ±20 % jitter derived from the attempt and a per-key seed. Two
/// transports with different keys therefore do not reconnect in lockstep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectPolicy {
    base: Duration,
    cap: Duration,
    max_attempts: u32,
}

impl ReconnectPolicy {
    /// Builds a policy. `cap` is raised to `base` when smaller and
    /// `max_attempts` is treated as at least one.
    #[must_use]
    pub const fn new(base: Duration, cap: Duration, max_attempts: u32) -> Self {
        let cap = if cap.as_millis() < base.as_millis() { base } else { cap };
        let max_attempts = if max_attempts == 0 { 1 } else { max_attempts };
        Self { base, cap, max_attempts }
    }

    /// Number of connection attempts the supervisor makes before giving up.
    #[must_use]
    pub const fn max_attempts(self) -> u32 {
        self.max_attempts
    }

    /// Delay before `attempt` (1-based), in milliseconds.
    ///
    /// The value is exponential (`base * 2^(attempt - 1)`), capped at `cap` and
    /// jittered by ±20 % with a deterministic seed, then clamped so it always
    /// stays within `[base, cap]`.
    #[must_use]
    pub fn delay_ms(&self, attempt: u32, jitter_seed: u64) -> u64 {
        let base = duration_millis(self.base).max(1);
        let cap = duration_millis(self.cap).max(base);
        // `attempt` is 1-based; clamp the exponent so the shift cannot overflow.
        let exponent = attempt.saturating_sub(1).min(31);
        let exponential = base.saturating_mul(1_u64 << exponent).min(cap);
        let permille = 800 + jitter_bits(attempt, jitter_seed) % 401;
        (exponential.saturating_mul(permille) / 1_000).clamp(base, cap)
    }
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self::new(DEFAULT_RECONNECT_BASE, DEFAULT_RECONNECT_CAP, DEFAULT_RECONNECT_ATTEMPTS)
    }
}

/// Saturating millisecond conversion for [`Duration`].
fn duration_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Deterministic 64-bit mix of the attempt and its seed.
///
/// Not cryptographic: it only spreads retries so different keys do not
/// reconnect in lockstep.
fn jitter_bits(attempt: u32, seed: u64) -> u64 {
    let mut mixed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(u64::from(attempt));
    mixed ^= mixed >> 33;
    mixed = mixed.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    mixed ^= mixed >> 33;
    mixed
}

/// Stable per-key seed for the reconnect jitter.
fn jitter_seed(key: &SshConnectionKey) -> u64 {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

/// One live SSH transport. Every channel shares the same handle through `Arc`.
struct Transport {
    key: SshConnectionKey,
    /// Serializes "ensure a handle" so concurrent channels never handshake
    /// twice for the same key.
    session: AsyncMutex<Option<Arc<ClientSession>>>,
    /// Explicit auth material for ephemeral (quick-connect) endpoints. When
    /// present it wins over [`RepositoryAuthResolver`], so a session that was
    /// never saved in the host repository can still authenticate and reconnect.
    auth: AsyncMutex<Option<RemoteAuth>>,
    /// Guarantees a single keepalive owner per transport.
    keepalive_started: AtomicBool,
    /// Set when the last channel closes so the keepalive owner stops.
    keepalive_stop: AtomicBool,
    /// Incremented on every fresh handle so a stale channel/keepalive task
    /// cannot invalidate a replacement session created on the same `Transport`.
    session_epoch: AtomicU64,
}

impl Transport {
    fn new(key: SshConnectionKey) -> Self {
        Self {
            key,
            session: AsyncMutex::new(None),
            auth: AsyncMutex::new(None),
            keepalive_started: AtomicBool::new(false),
            keepalive_stop: AtomicBool::new(false),
            session_epoch: AtomicU64::new(0),
        }
    }

    fn epoch(&self) -> u64 {
        self.session_epoch.load(Ordering::Acquire)
    }

    fn next_epoch(&self) -> u64 {
        self.session_epoch.fetch_add(1, Ordering::AcqRel).saturating_add(1)
    }

    fn request_keepalive_stop(&self) {
        self.keepalive_stop.store(true, Ordering::Release);
    }

    fn keepalive_should_stop(&self) -> bool {
        self.keepalive_stop.load(Ordering::Acquire)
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

/// Spanish error for a handshake that exceeded its deadline.
///
/// Only endpoint and deadline are reported: credentials and key material never
/// reach the message (ARK-009).
fn connect_timeout_error(hostname: &str, port: u16, budget: Duration) -> SshManagerError {
    SshManagerError::TransportLost(format!(
        "la conexión SSH a {hostname}:{port} superó el tiempo límite de {} s",
        budget.as_secs()
    ))
}

/// Spanish error for a channel open that exceeded [`CHANNEL_OPEN_TIMEOUT`].
fn channel_open_timeout_error() -> SshManagerError {
    SshManagerError::ChannelOpen(format!(
        "el servidor no respondió y se superó el tiempo límite de {} s",
        CHANNEL_OPEN_TIMEOUT.as_secs()
    ))
}

/// Maps a bounded handshake (`timeout(connect(...))`) into the adapter error.
///
/// An elapsed deadline becomes the Spanish [`SshManagerError::TransportLost`]
/// from [`connect_timeout_error`]; a real failure keeps its anyhow context so
/// host-key rejections stay actionable.
fn map_connect_result<T, E>(
    result: Result<Result<T, E>, Elapsed>,
    hostname: &str,
    port: u16,
    budget: Duration,
) -> Result<T, SshManagerError>
where
    E: fmt::Display,
{
    match result {
        Ok(Ok(session)) => Ok(session),
        Ok(Err(error)) => Err(SshManagerError::TransportLost(format!("{error:#}"))),
        Err(_elapsed) => Err(connect_timeout_error(hostname, port, budget)),
    }
}

/// Maps a bounded `channel_open_session` into the adapter error.
///
/// An elapsed deadline becomes the Spanish [`SshManagerError::ChannelOpen`]
/// from [`channel_open_timeout_error`]; a real russh failure keeps its detail.
fn map_channel_open_result<T, E>(
    result: Result<Result<T, E>, Elapsed>,
) -> Result<T, SshManagerError>
where
    E: fmt::Display,
{
    match result {
        Ok(Ok(channel)) => Ok(channel),
        Ok(Err(error)) => Err(SshManagerError::ChannelOpen(error.to_string())),
        Err(_elapsed) => Err(channel_open_timeout_error()),
    }
}

/// Input consumed by the task that pumps one channel.
enum ChannelInput {
    Data(Vec<u8>),
    Resize(u16, u16),
    Close,
}

/// Registry entry for an open channel.
struct ChannelHandle {
    key: SshConnectionKey,
    input: UnboundedSender<ChannelInput>,
    is_shell: bool,
}

/// State shared with the spawned channel tasks.
struct ManagerInner {
    resolver: Arc<RepositoryAuthResolver>,
    /// Handle used to spawn reconnect supervisors on the manager runtime.
    runtime: tokio::runtime::Handle,
    transports: Mutex<HashMap<SshConnectionKey, Arc<Transport>>>,
    channels: Mutex<HashMap<SshChannelId, ChannelHandle>>,
    next_channel: AtomicU64,
    states: Mutex<HashMap<SshConnectionKey, SshTransportState>>,
    subscribers: Mutex<Vec<Sender<(SshConnectionKey, SshTransportState)>>>,
    keepalive_interval: Duration,
    reconnect: ReconnectPolicy,
    /// Keys with a live reconnect supervisor; prevents duplicate retries.
    reconnecting: Mutex<HashSet<SshConnectionKey>>,
    /// Optional interactive host-key confirmation; `None` keeps TOFU auto-learn.
    prompter: Option<Arc<dyn HostKeyPrompter>>,
    /// Optional keyboard-interactive prompt handler (OTP/2FA); `None` fails
    /// closed when the server asks for answers.
    auth_prompter: Option<Arc<dyn AuthPrompter>>,
}

impl ManagerInner {
    fn new(
        resolver: Arc<RepositoryAuthResolver>,
        keepalive_interval: Duration,
        reconnect: ReconnectPolicy,
        runtime: tokio::runtime::Handle,
        prompter: Option<Arc<dyn HostKeyPrompter>>,
        auth_prompter: Option<Arc<dyn AuthPrompter>>,
    ) -> Self {
        Self {
            resolver,
            runtime,
            transports: Mutex::new(HashMap::new()),
            channels: Mutex::new(HashMap::new()),
            next_channel: AtomicU64::new(0),
            states: Mutex::new(HashMap::new()),
            subscribers: Mutex::new(Vec::new()),
            keepalive_interval,
            reconnect,
            reconnecting: Mutex::new(HashSet::new()),
            prompter,
            auth_prompter,
        }
    }

    /// Deadline for one connect+auth attempt.
    ///
    /// An interactive prompt can legitimately take up to [`AUTH_PROMPT_TIMEOUT`],
    /// so the base budget is extended by exactly that amount when a prompter is
    /// registered. Without one the historical [`ssh::CONNECT_TIMEOUT`] applies.
    fn connect_budget(&self) -> Duration {
        match self.auth_prompter {
            Some(_) => ssh::CONNECT_TIMEOUT.saturating_add(AUTH_PROMPT_TIMEOUT),
            None => ssh::CONNECT_TIMEOUT,
        }
    }

    /// Returns the transport for `key`, creating the entry on demand.
    fn transport_entry(&self, key: &SshConnectionKey) -> Arc<Transport> {
        let mut transports = lock(&self.transports);
        Arc::clone(
            transports.entry(key.clone()).or_insert_with(|| Arc::new(Transport::new(key.clone()))),
        )
    }

    /// Performs the handshake and authentication for `transport`.
    ///
    /// Returns the session and whether it was created now (`false` means a live
    /// session was already cached). Publishes nothing: callers decide which
    /// state to emit, so explicit opens and reconnect attempts never interleave
    /// spurious `Failed` events.
    async fn establish_session(
        &self,
        transport: &Arc<Transport>,
    ) -> Result<(Arc<ClientSession>, u64, bool), SshManagerError> {
        let mut slot = transport.session.lock().await;
        if let Some(session) = slot.as_ref() {
            if !session.is_closed() {
                return Ok((Arc::clone(session), transport.epoch(), false));
            }
        }
        *slot = None;

        let key = &transport.key;
        // Explicit quick-connect auth wins; saved hosts still resolve through
        // the repository. Cloning drops the guard before the handshake awaits.
        let auth = match transport.auth.lock().await.clone() {
            Some(auth) => auth,
            None => self.resolver.resolve(key)?,
        };
        let budget = self.connect_budget();
        // Resolve the jump chain before the deadline: repository lookups are
        // local and a cycle/depth error must surface without waiting.
        let chain = self.jump_chain(key.host_id)?;
        let session = map_connect_result(
            tokio::time::timeout(budget, self.handshake_chain(&chain, key, &auth)).await,
            &key.hostname,
            key.port,
            budget,
        )?;

        let session = Arc::new(session);
        let epoch = transport.next_epoch();
        *slot = Some(Arc::clone(&session));
        Ok((session, epoch, true))
    }

    /// Builds the ordered jump chain for `target_id`.
    ///
    /// Index 0 is the target; the last item is the outermost bastion that is
    /// reached over plain TCP. An empty vector means a direct connection: the
    /// target is not persisted (quick connect) or has no bastion.
    ///
    /// Cycles, longer-than-allowed chains and missing bastions are rejected with
    /// a Spanish error before any socket is opened.
    fn jump_chain(&self, target_id: HostId) -> Result<Vec<Host>, SshManagerError> {
        if self.resolver.lookup_host(target_id).is_none() {
            // Quick-connect endpoints are never saved, so they cannot reference a
            // bastion; connecting directly is the only sensible behaviour.
            return Ok(Vec::new());
        }

        jump_depth(target_id, |id| self.resolver.lookup_host(id)).map_err(jump_chain_error)?;

        let mut chain = Vec::new();
        let mut current = target_id;
        loop {
            let host = self.resolver.find_host(current)?;
            let next = host.jump_host_id();
            chain.push(host);
            match next {
                Some(next) if chain.len() <= MAX_JUMP_DEPTH => current = next,
                Some(_) => return Err(jump_chain_error(HostError::JumpTooDeep)),
                None => break,
            }
        }
        Ok(chain)
    }

    /// Performs the handshake for every hop of `chain`, tunneling each inner
    /// handshake over a `direct-tcpip` channel opened on the previous session.
    ///
    /// Host-key verification runs per hop against that host's own endpoint, and
    /// each bastion authenticates with its own resolved credentials. The target
    /// keeps the auth material already resolved for `key` (explicit quick-connect
    /// auth included).
    async fn handshake_chain(
        &self,
        chain: &[Host],
        key: &SshConnectionKey,
        target_auth: &RemoteAuth,
    ) -> anyhow::Result<ClientSession> {
        let Some(outermost) = chain.last() else {
            return ssh::connect_with_prompters(
                &key.hostname,
                key.port,
                &key.username,
                target_auth,
                self.prompter.clone(),
                self.auth_prompter.clone(),
            )
            .await;
        };

        let explicit = (outermost.id() == key.host_id).then_some(target_auth);
        let mut session = self.connect_hop(outermost, explicit).await?;

        // From the outermost bastion inwards, ending with the target itself.
        for host in chain.iter().rev().skip(1) {
            let endpoint = format!("{}:{}", host.hostname(), host.port());
            let channel = tokio::time::timeout(
                CHANNEL_OPEN_TIMEOUT,
                session.channel_open_direct_tcpip(
                    host.hostname(),
                    u32::from(host.port()),
                    "127.0.0.1",
                    0,
                ),
            )
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "el canal direct-tcpip hacia {endpoint} superó el tiempo límite de {} s",
                    CHANNEL_OPEN_TIMEOUT.as_secs()
                )
            })?
            .map_err(|error| {
                anyhow::anyhow!("no se pudo abrir el canal direct-tcpip hacia {endpoint}: {error}")
            })?;

            let auth = if host.id() == key.host_id {
                target_auth.clone()
            } else {
                self.resolver.auth_for_host(host).map_err(|error| anyhow::anyhow!(error))?
            };
            session = ssh::connect_over_stream(
                host.hostname(),
                host.port(),
                host.username(),
                &auth,
                self.prompter.clone(),
                self.auth_prompter.clone(),
                channel.into_stream(),
            )
            .await?;
        }

        Ok(session)
    }

    /// Connects and authenticates one hop over plain TCP.
    async fn connect_hop(
        &self,
        host: &Host,
        explicit: Option<&RemoteAuth>,
    ) -> anyhow::Result<ClientSession> {
        let auth = match explicit {
            Some(auth) => auth.clone(),
            None => self.resolver.auth_for_host(host).map_err(|error| anyhow::anyhow!(error))?,
        };
        ssh::connect_with_prompters(
            host.hostname(),
            host.port(),
            host.username(),
            &auth,
            self.prompter.clone(),
            self.auth_prompter.clone(),
        )
        .await
    }

    /// Ensures there is a live, authenticated handle for `transport`.
    ///
    /// The first caller performs the handshake; concurrent callers wait on the
    /// same async mutex and then reuse the handle. A fresh session publishes
    /// `Connected`; a failed attempt publishes `Failed` for the channel
    /// consumer.
    async fn ensure_session(
        &self,
        transport: &Arc<Transport>,
    ) -> Result<(Arc<ClientSession>, u64), SshManagerError> {
        match self.establish_session(transport).await {
            Ok((session, epoch, created)) => {
                if created {
                    self.publish(&transport.key, SshTransportState::Connected);
                }
                Ok((session, epoch))
            }
            Err(error) => {
                self.publish(&transport.key, SshTransportState::Failed(error.to_string()));
                Err(error)
            }
        }
    }

    /// Whether `key` currently has a live, authenticated session.
    async fn has_live_session(&self, key: &SshConnectionKey) -> bool {
        let transport = { lock(&self.transports).get(key).cloned() };
        let Some(transport) = transport else {
            return false;
        };
        let slot = transport.session.lock().await;
        slot.as_ref().is_some_and(|session| !session.is_closed())
    }

    fn publish(&self, key: &SshConnectionKey, state: SshTransportState) {
        lock(&self.states).insert(key.clone(), state.clone());
        let mut subscribers = lock(&self.subscribers);
        subscribers.retain(|sender| sender.send((key.clone(), state.clone())).is_ok());
    }

    /// Drops a transport whose handle died and tells every subscriber.
    ///
    /// Sequence: publish `Disconnected` and start the reconnect supervisor (one
    /// per key). The supervisor retries the transport without touching the
    /// channels; a later `open_channel` starts the keepalive owner again.
    ///
    /// A channel task belonging to an already-replaced transport is a no-op:
    /// only the registered transport may be invalidated.
    fn invalidate_transport(self: &Arc<Self>, transport: &Arc<Transport>) {
        if !self.remove_transport(transport) {
            return;
        }
        self.publish(&transport.key, SshTransportState::Disconnected);
        self.start_reconnect(transport.key.clone(), Some(Arc::clone(transport)));
    }

    /// Removes `transport` from the registry, returning whether it was still the
    /// registered one.
    ///
    /// Channel tasks for an already-replaced transport must not evict the newer
    /// one, hence the pointer check.
    fn remove_transport(&self, transport: &Arc<Transport>) -> bool {
        let mut transports = lock(&self.transports);
        let stale =
            transports.get(&transport.key).is_some_and(|current| Arc::ptr_eq(current, transport));
        if stale {
            transports.remove(&transport.key);
        }
        stale
    }

    /// The keepalive owner failed: publish a Spanish failure, drop the transport
    /// and let the reconnect supervisor retry.
    ///
    /// A failure reported by an already-replaced transport is ignored so a
    /// stale task cannot flap the newer connection.
    fn fail_keepalive(
        self: &Arc<Self>,
        transport: &Arc<Transport>,
        epoch: u64,
        error: &russh::Error,
    ) {
        if transport.epoch() != epoch || !self.remove_transport(transport) {
            return;
        }
        self.publish(&transport.key, keepalive_failure_state(error));
        self.start_reconnect(transport.key.clone(), Some(Arc::clone(transport)));
    }

    /// A channel task ended: only a dead handle invalidates the transport.
    fn note_channel_end(
        self: &Arc<Self>,
        transport: &Arc<Transport>,
        session: &ClientSession,
        epoch: u64,
    ) {
        if transport.epoch() == epoch && session.is_closed() {
            self.invalidate_transport(transport);
        }
    }

    fn has_channels_for(&self, key: &SshConnectionKey) -> bool {
        lock(&self.channels).values().any(|handle| handle.key == *key)
    }

    /// Claims the reconnect slot for `key`. Returns `false` when a supervisor is
    /// already running, so failures never stack duplicate retries.
    fn claim_reconnect(&self, key: &SshConnectionKey) -> bool {
        lock(&self.reconnecting).insert(key.clone())
    }

    /// Releases the reconnect slot once the supervisor ends.
    fn release_reconnect(&self, key: &SshConnectionKey) {
        lock(&self.reconnecting).remove(key);
    }

    /// Whether a reconnect supervisor currently owns `key`.
    #[cfg(test)]
    fn reconnect_running(&self, key: &SshConnectionKey) -> bool {
        lock(&self.reconnecting).contains(key)
    }

    /// Starts the single reconnect supervisor for `key`, if none is running.
    ///
    /// The supervisor runs on the manager's tokio runtime, never on the UI
    /// thread. Duplicate failures for the same key are folded into the running
    /// supervisor. `retired` is the dead transport, kept alive just long enough
    /// to clone its explicit quick-connect auth before the replacement is
    /// created.
    fn start_reconnect(self: &Arc<Self>, key: SshConnectionKey, retired: Option<Arc<Transport>>) {
        if !self.claim_reconnect(&key) {
            return;
        }
        let inner = Arc::clone(self);
        self.runtime.spawn(async move {
            let auth = match retired {
                Some(transport) => transport.auth.lock().await.clone(),
                None => None,
            };
            let lease = ReconnectLease { inner, key };
            run_reconnect(&lease.inner, &lease.key, auth).await;
        });
    }

    fn remove_channel(&self, channel: SshChannelId) {
        lock(&self.channels).remove(&channel);
    }
}

/// Releases the per-key reconnect slot when the supervisor ends, including on
/// early return or panic.
struct ReconnectLease {
    inner: Arc<ManagerInner>,
    key: SshConnectionKey,
}

impl Drop for ReconnectLease {
    fn drop(&mut self) {
        self.inner.release_reconnect(&self.key);
    }
}

/// Reconnect supervisor for one key (ADR 0007 wave 7, ARK-202).
///
/// Publishes `Reconnecting` before each tokio sleep, retries the same auth and
/// handshake path used by `ensure_session`, and finishes with `Connected` or a
/// Spanish `Failed` once the policy budget is spent.
///
/// It never replays shell/exec channels: restoring tabs and the per-tab
/// `Reconnecting` status is the next backend/UI task.
async fn run_reconnect(
    inner: &Arc<ManagerInner>,
    key: &SshConnectionKey,
    auth: Option<RemoteAuth>,
) {
    let policy = inner.reconnect;
    let seed = jitter_seed(key);
    let mut last_error = None;

    for attempt in 1..=policy.max_attempts() {
        let delay = policy.delay_ms(attempt, seed);
        inner.publish(key, SshTransportState::Reconnecting { attempt, retry_in_ms: delay });
        tokio::time::sleep(Duration::from_millis(delay)).await;

        // An explicit `open_channel` may have restored the transport during the
        // backoff. A live session already published `Connected`: stop instead
        // of tearing it down or handshaking again.
        if inner.has_live_session(key).await {
            return;
        }

        // Nobody is listening anymore (all tabs closed): stop retrying.
        if !inner.has_channels_for(key) {
            return;
        }

        let transport = inner.transport_entry(key);
        if let Some(auth) = &auth {
            // The replacement transport starts empty; restore the ephemeral
            // quick-connect credentials so the retry never hits the resolver.
            *transport.auth.lock().await = Some(auth.clone());
        }
        match inner.establish_session(&transport).await {
            Ok((_session, _epoch, _created)) => {
                // `establish_session` publishes nothing; this is the single
                // `Connected` event of the reconnect cycle.
                inner.publish(key, SshTransportState::Connected);
                return;
            }
            Err(error) => last_error = Some(error.to_string()),
        }
    }

    let detail = last_error.unwrap_or_else(|| "sin detalle".to_string());
    inner.publish(
        key,
        SshTransportState::Failed(format!(
            "no se pudo restablecer la conexión SSH tras {} intentos: {detail}",
            policy.max_attempts()
        )),
    );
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
        Self::build(resolver, DEFAULT_KEEPALIVE_INTERVAL, ReconnectPolicy::default(), None, None)
    }

    /// Builds the manager with an interactive host-key prompter.
    ///
    /// # Errors
    ///
    /// Returns the runtime build error when the worker threads cannot start.
    pub fn with_prompter(
        resolver: Arc<RepositoryAuthResolver>,
        prompter: Arc<dyn HostKeyPrompter>,
    ) -> std::io::Result<Self> {
        Self::build(
            resolver,
            DEFAULT_KEEPALIVE_INTERVAL,
            ReconnectPolicy::default(),
            Some(prompter),
            None,
        )
    }

    /// Builds the manager with a keyboard-interactive prompter (ARK-225).
    ///
    /// Without it, servers that ask for an OTP or 2FA token fail closed with a
    /// Spanish error instead of leaving the handshake waiting.
    ///
    /// # Errors
    ///
    /// Returns the runtime build error when the worker threads cannot start.
    pub fn with_auth_prompter(
        resolver: Arc<RepositoryAuthResolver>,
        auth_prompter: Arc<dyn AuthPrompter>,
    ) -> std::io::Result<Self> {
        Self::build(
            resolver,
            DEFAULT_KEEPALIVE_INTERVAL,
            ReconnectPolicy::default(),
            None,
            Some(auth_prompter),
        )
    }

    /// Builds the manager with both interactive prompters.
    ///
    /// # Errors
    ///
    /// Returns the runtime build error when the worker threads cannot start.
    pub fn with_prompters(
        resolver: Arc<RepositoryAuthResolver>,
        host_key_prompter: Arc<dyn HostKeyPrompter>,
        auth_prompter: Arc<dyn AuthPrompter>,
    ) -> std::io::Result<Self> {
        Self::build(
            resolver,
            DEFAULT_KEEPALIVE_INTERVAL,
            ReconnectPolicy::default(),
            Some(host_key_prompter),
            Some(auth_prompter),
        )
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
        Self::build(resolver, interval, ReconnectPolicy::default(), None, None)
    }

    /// Builds the manager with a custom keepalive interval and reconnect policy.
    ///
    /// Used by tests that cannot wait for the default backoff and by future
    /// configuration.
    ///
    /// # Errors
    ///
    /// Returns the runtime build error when the worker threads cannot start.
    pub fn with_policies(
        resolver: Arc<RepositoryAuthResolver>,
        keepalive_interval: Duration,
        reconnect: ReconnectPolicy,
    ) -> std::io::Result<Self> {
        Self::build(resolver, keepalive_interval, reconnect, None, None)
    }

    fn build(
        resolver: Arc<RepositoryAuthResolver>,
        keepalive_interval: Duration,
        reconnect: ReconnectPolicy,
        prompter: Option<Arc<dyn HostKeyPrompter>>,
        auth_prompter: Option<Arc<dyn AuthPrompter>>,
    ) -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("arka-ssh-manager")
            .build()?;
        let handle = runtime.handle().clone();
        Ok(Self {
            runtime,
            inner: Arc::new(ManagerInner::new(
                resolver,
                keepalive_interval,
                reconnect,
                handle,
                prompter,
                auth_prompter,
            )),
        })
    }

    /// Registers a channel and spawns its task, optionally seeding explicit auth
    /// on the transport first.
    ///
    /// `blocking_lock` is safe here: this runs on the caller's thread (the UI
    /// thread for `SshTerminalBackend`), never from inside the manager runtime,
    /// and the mutex only guards an `Option<RemoteAuth>`.
    fn open_channel_internal(
        &self,
        key: &SshConnectionKey,
        request: SshChannelRequest,
        auth: Option<RemoteAuth>,
    ) -> Result<(SshChannelId, Receiver<SshChannelEvent>), SshManagerError> {
        let id = SshChannelId::new(
            self.inner.next_channel.fetch_add(1, Ordering::Relaxed).saturating_add(1),
        );
        let is_shell = matches!(request, SshChannelRequest::Shell { .. });

        let (events_tx, events_rx) = mpsc::channel();
        let (input_tx, input_rx) = unbounded_channel();

        let transport = self.inner.transport_entry(key);
        if let Some(auth) = auth {
            *transport.auth.blocking_lock() = Some(auth);
        }
        lock(&self.inner.channels)
            .insert(id, ChannelHandle { key: key.clone(), input: input_tx, is_shell });

        let inner = Arc::clone(&self.inner);
        self.runtime.spawn(async move {
            run_channel(inner, transport, id, request, input_rx, events_tx).await;
        });

        Ok((id, events_rx))
    }

    /// Runs `operation` against the shared, authenticated session for `key`.
    ///
    /// This keeps `russh` out of the application: the SFTP adapter hands the
    /// manager an opaque async block, which runs on the same runtime and reuses
    /// the transport already opened for the terminal and metrics (ADR 0007).
    /// The call blocks the caller until the operation finishes, exactly like the
    /// synchronous port it implements.
    pub(crate) fn with_session<T, F>(
        &self,
        key: &SshConnectionKey,
        operation: F,
    ) -> Result<T, SshManagerError>
    where
        T: Send + 'static,
        F: FnOnce(
                Arc<ClientSession>,
            ) -> Pin<Box<dyn Future<Output = Result<T, SshManagerError>> + Send>>
            + Send
            + 'static,
    {
        let (sender, receiver) = mpsc::channel();
        let inner = Arc::clone(&self.inner);
        let key = key.clone();
        self.runtime.spawn(async move {
            let result = run_session_operation(inner, key, operation).await;
            let _ = sender.send(result);
        });
        match receiver.recv() {
            Ok(result) => result,
            Err(_) => Err(SshManagerError::TransportLost(
                "el gestor SSH terminó antes de completar la operación".to_string(),
            )),
        }
    }
}

/// Ensures a live session for `key`, claims the keepalive owner and runs the
/// opaque operation over it.
async fn run_session_operation<T, F>(
    inner: Arc<ManagerInner>,
    key: SshConnectionKey,
    operation: F,
) -> Result<T, SshManagerError>
where
    F: FnOnce(
        Arc<ClientSession>,
    ) -> Pin<Box<dyn Future<Output = Result<T, SshManagerError>> + Send>>,
{
    let transport = inner.transport_entry(&key);
    let (session, epoch) = inner.ensure_session(&transport).await?;
    spawn_keepalive(&inner, &transport, Arc::clone(&session), epoch);
    operation(session).await
}

impl SshConnectionManager for RusshConnectionManager {
    fn open_channel(
        &self,
        key: &SshConnectionKey,
        request: SshChannelRequest,
    ) -> Result<(SshChannelId, Receiver<SshChannelEvent>), SshManagerError> {
        self.open_channel_internal(key, request, None)
    }

    fn open_channel_with_auth(
        &self,
        key: &SshConnectionKey,
        auth: &RemoteAuth,
        request: SshChannelRequest,
    ) -> Result<(SshChannelId, Receiver<SshChannelEvent>), SshManagerError> {
        self.open_channel_internal(key, request, Some(auth.clone()))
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

        if !self.inner.has_channels_for(&handle.key) {
            let transport = lock(&self.inner.transports).remove(&handle.key);
            if let Some(transport) = transport {
                transport.request_keepalive_stop();
                self.inner.publish(&handle.key, SshTransportState::Disconnected);
            }
        }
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
    let (session, epoch) = match inner.ensure_session(&transport).await {
        Ok(result) => result,
        Err(error) => {
            let _ = events.send(SshChannelEvent::Error(error.to_string()));
            let _ = events.send(SshChannelEvent::Eof);
            inner.remove_channel(id);
            return;
        }
    };

    // Exactly one keepalive owner per transport, not per channel.
    spawn_keepalive(&inner, &transport, Arc::clone(&session), epoch);

    let mut channel = match map_channel_open_result(
        tokio::time::timeout(CHANNEL_OPEN_TIMEOUT, session.channel_open_session()).await,
    ) {
        Ok(channel) => channel,
        Err(error) => {
            inner.note_channel_end(&transport, &session, epoch);
            let _ = events.send(SshChannelEvent::Error(error.to_string()));
            let _ = events.send(SshChannelEvent::Eof);
            inner.remove_channel(id);
            return;
        }
    };

    if let Err(message) = setup_channel(&channel, &request).await {
        inner.note_channel_end(&transport, &session, epoch);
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

    let _ = channel.close().await;
    inner.note_channel_end(&transport, &session, epoch);
    let _ = events.send(SshChannelEvent::Eof);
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
/// and the next `open_channel` restarts it. A transport restored by the
/// reconnect supervisor has no channel yet, so its keepalive starts with the
/// first `open_channel`. End-to-end ownership needs ARK-901.
fn spawn_keepalive(
    inner: &Arc<ManagerInner>,
    transport: &Arc<Transport>,
    session: Arc<ClientSession>,
    epoch: u64,
) {
    if !transport.claim_keepalive() {
        return;
    }

    let inner = Arc::clone(inner);
    let transport = Arc::clone(transport);
    tokio::spawn(async move {
        run_keepalive(inner, transport, session, epoch).await;
    });
}

/// Keepalive owner loop for one transport.
///
/// Sleeps the configured interval and stops when the handle is already closed or
/// when `keepalive(want_reply = true)` fails. Either path invalidates the
/// transport: the failure is published, the transport is dropped and the
/// reconnect supervisor takes over. Channel tasks are untouched: the failure is
/// scoped to the transport.
///
/// End-to-end keepalive against a real server needs ARK-901.
async fn run_keepalive(
    inner: Arc<ManagerInner>,
    transport: Arc<Transport>,
    session: Arc<ClientSession>,
    epoch: u64,
) {
    let interval = inner.keepalive_interval;
    loop {
        tokio::time::sleep(interval).await;
        if transport.keepalive_should_stop() {
            break;
        }
        if !should_keepalive(session.is_closed()) {
            // The handle died without a keepalive error: still reconnect.
            inner.note_channel_end(&transport, &session, epoch);
            break;
        }
        if let Err(error) = session.send_keepalive(true).await {
            inner.fail_keepalive(&transport, epoch, &error);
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
                jump_host_id: None,
                shell_enabled: true,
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
            Ok(RemoteAuth::Password("secreto".to_string().into()))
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
                jump_host_id: None,
                shell_enabled: true,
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
    fn open_channel_with_auth_uses_explicit_credentials_for_an_unsaved_host() {
        // No host exists in the repository: the resolver alone would fail with
        // `Unavailable`. The explicit auth must be used instead.
        let resolver = Arc::new(RepositoryAuthResolver::new(
            Arc::new(MemoryHosts(Mutex::new(HashMap::new()))),
            Arc::new(MemorySecrets::empty()),
        ));
        let manager = RusshConnectionManager::new(resolver).expect("runtime");
        let key = SshConnectionKey {
            host_id: HostId::new(),
            hostname: "127.0.0.1".to_string(),
            port: 1,
            username: "nadie".to_string(),
            auth_kind: SshAuthKind::Password,
        };

        let (_id, events) = manager
            .open_channel_with_auth(
                &key,
                &RemoteAuth::Password("secreto".to_string().into()),
                SshChannelRequest::Shell { cols: 80, rows: 24 },
            )
            .expect("abrir shell");

        // 127.0.0.1:1 refuses immediately, so the channel task reports a real
        // transport failure rather than the resolver's `Unavailable`.
        match events.recv_timeout(Duration::from_secs(10)).expect("evento del canal") {
            SshChannelEvent::Error(message) => {
                assert!(
                    !message.contains("no está disponible"),
                    "el auth explícito no debe pasar por el resolver: {message}"
                );
            }
            other => panic!("se esperaba un error de conexión, llegó {other:?}"),
        }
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

    /// Prompter that always cancels; used only to assert the budget wiring.
    struct NeverPrompter;

    impl AuthPrompter for NeverPrompter {
        fn prompt(
            &self,
            _details: crate::auth_prompt::AuthPromptDetails,
        ) -> Option<crate::auth_prompt::AuthPromptResponse> {
            None
        }
    }

    #[test]
    fn auth_prompter_extends_the_connect_budget() {
        let (_key, resolver) = unreachable_key();
        let plain = RusshConnectionManager::new(resolver).expect("runtime");
        assert_eq!(
            plain.inner.connect_budget(),
            ssh::CONNECT_TIMEOUT,
            "sin prompter se conserva el límite histórico"
        );

        let (_key, resolver) = unreachable_key();
        let interactive =
            RusshConnectionManager::with_auth_prompter(resolver, Arc::new(NeverPrompter))
                .expect("runtime");
        assert_eq!(
            interactive.inner.connect_budget(),
            ssh::CONNECT_TIMEOUT + AUTH_PROMPT_TIMEOUT,
            "un prompt interactivo necesita su propio margen"
        );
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
        // A one-hour backoff keeps the supervisor asleep, so this test observes
        // only the synchronous failure publication and teardown.
        let manager = RusshConnectionManager::with_policies(
            resolver,
            DEFAULT_KEEPALIVE_INTERVAL,
            ReconnectPolicy::new(Duration::from_secs(3_600), Duration::from_secs(3_600), 1),
        )
        .expect("runtime");
        let subscriber = manager.subscribe_transport();
        let transport = manager.inner.transport_entry(&key);

        manager.inner.fail_keepalive(&transport, transport.epoch(), &russh::Error::SendError);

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
        assert!(
            manager.inner.reconnect_running(&key),
            "un fallo del keepalive debe arrancar el supervisor de reconexión"
        );
    }

    #[test]
    fn invalidated_transport_publishes_disconnected_then_reconnects() {
        let (key, resolver) = unreachable_key();
        // Keep the supervisor asleep so the assertion is deterministic.
        let manager = RusshConnectionManager::with_policies(
            resolver,
            DEFAULT_KEEPALIVE_INTERVAL,
            ReconnectPolicy::new(Duration::from_secs(3_600), Duration::from_secs(3_600), 1),
        )
        .expect("runtime");
        let subscriber = manager.subscribe_transport();
        let transport = manager.inner.transport_entry(&key);

        manager.inner.invalidate_transport(&transport);

        let (_key, state) = subscriber
            .recv_timeout(Duration::from_secs(1))
            .expect("la invalidación debe publicar su estado");
        assert_eq!(state, SshTransportState::Disconnected);
        assert!(!lock(&manager.inner.transports).contains_key(&key));
        assert!(manager.inner.reconnect_running(&key), "debe arrancar el supervisor");
    }

    #[test]
    fn a_stale_transport_failure_does_not_flap_the_replacement() {
        let (key, resolver) = unreachable_key();
        let manager = RusshConnectionManager::new(resolver).expect("runtime");
        let stale = manager.inner.transport_entry(&key);
        let replacement = Arc::new(Transport::new(key.clone()));
        lock(&manager.inner.transports).insert(key.clone(), Arc::clone(&replacement));
        let subscriber = manager.subscribe_transport();

        manager.inner.fail_keepalive(&stale, stale.epoch(), &russh::Error::SendError);

        assert_eq!(
            manager.transport_state(&key),
            None,
            "un fallo obsoleto no debe publicar estado"
        );
        assert!(!manager.inner.reconnect_running(&key), "ni arrancar una reconexión");
        assert!(
            lock(&manager.inner.transports)
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, &replacement)),
            "el transporte nuevo no debe expulsarse"
        );
        assert!(subscriber.recv_timeout(Duration::from_millis(50)).is_err(), "sin eventos");
    }

    #[test]
    fn reconnect_policy_grows_exponentially_and_caps_at_thirty_seconds() {
        let policy = ReconnectPolicy::default();
        let delays: Vec<u64> = (1..=12).map(|attempt| policy.delay_ms(attempt, 42)).collect();

        assert!(
            delays[..6].windows(2).all(|window| window[0] <= window[1]),
            "el retardo debe crecer antes del techo: {delays:?}"
        );
        assert!((500..=600).contains(&delays[0]), "primer retardo fuera de rango: {}", delays[0]);
        assert!(delays.iter().all(|delay| *delay <= 30_000), "sin superar el techo: {delays:?}");
        assert_eq!(
            delays.iter().copied().max(),
            Some(30_000),
            "el retardo debe alcanzar el techo: {delays:?}"
        );
    }

    #[test]
    fn reconnect_policy_stays_within_bounds_for_every_seed_and_attempt() {
        let policy = ReconnectPolicy::default();
        for seed in 0..=64_u64 {
            for attempt in 0..=12 {
                let delay = policy.delay_ms(attempt, seed);
                assert!(
                    (500..=30_000).contains(&delay),
                    "retardo {delay} fuera de [500, 30 000] (intento {attempt}, semilla {seed})"
                );
            }
        }
    }

    #[test]
    fn reconnect_policy_jitter_differs_between_seeds() {
        let policy = ReconnectPolicy::default();
        let distinct: HashSet<u64> = (0..32_u64).map(|seed| policy.delay_ms(1, seed)).collect();

        assert!(distinct.len() > 1, "el jitter debería variar entre semillas: {distinct:?}");
    }

    #[test]
    fn reconnect_supervisor_is_claimed_once_per_key() {
        let (key, resolver) = unreachable_key();
        let manager = RusshConnectionManager::new(resolver).expect("runtime");

        assert!(manager.inner.claim_reconnect(&key), "el primer fallo debe iniciar el supervisor");
        assert!(!manager.inner.claim_reconnect(&key), "un segundo fallo no debe duplicarlo");
        assert!(manager.inner.reconnect_running(&key));

        manager.inner.release_reconnect(&key);
        assert!(!manager.inner.reconnect_running(&key), "al terminar se libera la clave");
        assert!(manager.inner.claim_reconnect(&key), "un fallo posterior puede reintentar");
    }

    #[test]
    fn keepalive_failure_runs_the_supervisor_until_attempts_run_out() {
        let (key, resolver) = unreachable_key();
        let policy = ReconnectPolicy::new(Duration::from_millis(5), Duration::from_millis(10), 2);
        let manager =
            RusshConnectionManager::with_policies(resolver, DEFAULT_KEEPALIVE_INTERVAL, policy)
                .expect("runtime");
        let subscriber = manager.subscribe_transport();
        let transport = manager.inner.transport_entry(&key);
        // The supervisor must have a live channel to keep retrying.
        let (input, _rx) = unbounded_channel();
        lock(&manager.inner.channels).insert(
            SshChannelId::new(999),
            ChannelHandle { key: key.clone(), input, is_shell: true },
        );

        manager.inner.fail_keepalive(&transport, transport.epoch(), &russh::Error::SendError);
        assert!(manager.inner.reconnect_running(&key), "el fallo debe arrancar el supervisor");

        let mut states = Vec::new();
        while states.len() < 4 {
            let (_key, state) = subscriber
                .recv_timeout(Duration::from_secs(10))
                .expect("el supervisor debe publicar cada intento");
            states.push(state);
        }

        assert!(
            matches!(&states[0], SshTransportState::Failed(_)),
            "primero el fallo inmediato: {:?}",
            states[0]
        );
        match &states[1] {
            SshTransportState::Reconnecting { attempt: 1, retry_in_ms } => {
                assert!((5..=10).contains(retry_in_ms), "retardo inesperado: {retry_in_ms}");
            }
            other => panic!("estado inesperado: {other:?}"),
        }
        assert!(
            matches!(&states[2], SshTransportState::Reconnecting { attempt: 2, .. }),
            "estado inesperado: {:?}",
            states[2]
        );
        match &states[3] {
            SshTransportState::Failed(message) => {
                assert!(message.contains("restablecer"), "mensaje inesperado: {message}");
            }
            other => panic!("estado inesperado: {other:?}"),
        }

        let deadline = Instant::now() + Duration::from_secs(1);
        while manager.inner.reconnect_running(&key) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!manager.inner.reconnect_running(&key), "el supervisor debe liberar la clave");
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

    /// Produces a real [`Elapsed`] without touching the network: a pending
    /// future always exceeds a one-millisecond deadline.
    fn timed_out() -> Elapsed {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime de prueba");
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_millis(1), std::future::pending::<()>())
                .await
                .expect_err("una tarea pendiente debe agotar el tiempo")
        })
    }

    #[test]
    fn connection_timeouts_are_ordered_and_bounded() {
        assert!(ssh::CONNECT_TIMEOUT > Duration::ZERO, "conectar necesita un límite");
        assert!(CHANNEL_OPEN_TIMEOUT > Duration::ZERO, "abrir canal necesita un límite");
        assert!(
            CHANNEL_OPEN_TIMEOUT < ssh::CONNECT_TIMEOUT,
            "abrir un canal ({CHANNEL_OPEN_TIMEOUT:?}) debe ser más corto que conectar ({:?})",
            ssh::CONNECT_TIMEOUT
        );
        assert!(
            ssh::CONNECT_TIMEOUT <= Duration::from_secs(30),
            "conectar no debe esperar más de 30 s: {:?}",
            ssh::CONNECT_TIMEOUT
        );
        assert!(
            CHANNEL_OPEN_TIMEOUT <= Duration::from_secs(30),
            "abrir canal no debe esperar más de 30 s: {CHANNEL_OPEN_TIMEOUT:?}"
        );
    }

    #[test]
    fn elapsed_connect_maps_to_a_spanish_transport_error_without_secrets() {
        let password = "hunter2-super-secreto";
        let error = match map_connect_result::<ClientSession, std::io::Error>(
            Err(timed_out()),
            "srv.example.com",
            2222,
            ssh::CONNECT_TIMEOUT,
        ) {
            Ok(_) => panic!("un timeout no puede devolver una sesión"),
            Err(error) => error,
        };

        assert!(
            matches!(error, SshManagerError::TransportLost(_)),
            "variante inesperada: {error:?}"
        );
        let message = error.to_string();
        assert!(message.contains("tiempo límite"), "mensaje inesperado: {message}");
        assert!(message.contains("srv.example.com:2222"), "mensaje inesperado: {message}");
        assert!(!message.contains(password), "el mensaje no debe filtrar credenciales: {message}");
    }

    #[test]
    fn elapsed_channel_open_maps_to_a_spanish_channel_error() {
        let error = match map_channel_open_result::<(), String>(Err(timed_out())) {
            Ok(()) => panic!("un timeout no puede abrir el canal"),
            Err(error) => error,
        };

        assert!(matches!(error, SshManagerError::ChannelOpen(_)), "variante inesperada: {error:?}");
        let message = error.to_string();
        assert!(message.contains("no se pudo abrir el canal SSH"), "mensaje inesperado: {message}");
        assert!(message.contains("tiempo límite"), "mensaje inesperado: {message}");
    }

    #[test]
    fn real_connect_error_is_kept_in_the_transport_error() {
        let error = match map_connect_result::<ClientSession, &str>(
            Ok(Err("host key cambiada")),
            "srv",
            22,
            ssh::CONNECT_TIMEOUT,
        ) {
            Ok(_) => panic!("un error no puede devolver una sesión"),
            Err(error) => error,
        };

        assert!(
            matches!(&error, SshManagerError::TransportLost(detail) if detail.contains("host key cambiada")),
            "variante inesperada: {error:?}"
        );
    }

    fn host_with_jump(id: HostId, jump: Option<HostId>) -> Host {
        Host::create(
            id,
            NewHost {
                name: "Host de prueba".to_string(),
                hostname: "srv.example.com".to_string(),
                port: Some(2222),
                username: "deploy".to_string(),
                auth: AuthMethod::Agent,
                tags: vec![],
                group: None,
                jump_host_id: jump,
                shell_enabled: true,
            },
            Utc::now(),
        )
        .expect("valid host fixture")
    }

    fn manager_with_hosts(hosts: Vec<Host>) -> RusshConnectionManager {
        let mut map = HashMap::new();
        for host in hosts {
            map.insert(host.id(), host);
        }
        let resolver = RepositoryAuthResolver::new(
            Arc::new(MemoryHosts(Mutex::new(map))),
            Arc::new(MemorySecrets::empty()),
        );
        RusshConnectionManager::new(Arc::new(resolver)).expect("runtime")
    }

    #[test]
    fn jump_chain_is_empty_for_unpersisted_quick_connect_targets() {
        let manager = manager_with_hosts(vec![]);
        assert_eq!(manager.inner.jump_chain(HostId::new()), Ok(Vec::new()));
    }

    #[test]
    fn jump_chain_orders_target_then_bastions() {
        let target_id = HostId::new();
        let bastion_id = HostId::new();
        let manager = manager_with_hosts(vec![
            host_with_jump(target_id, Some(bastion_id)),
            host_with_jump(bastion_id, None),
        ]);

        let chain = manager.inner.jump_chain(target_id).expect("cadena válida");
        let ids: Vec<HostId> = chain.iter().map(Host::id).collect();
        assert_eq!(ids, vec![target_id, bastion_id]);
    }

    #[test]
    fn jump_chain_rejects_a_cycle_with_a_spanish_error() {
        let a = HostId::new();
        let b = HostId::new();
        let manager =
            manager_with_hosts(vec![host_with_jump(a, Some(b)), host_with_jump(b, Some(a))]);

        let error = manager.inner.jump_chain(a).expect_err("un ciclo debe rechazarse");
        assert!(error.to_string().contains("ciclo"), "mensaje inesperado: {error}");
    }

    #[test]
    fn jump_chain_rejects_a_chain_longer_than_three_and_names_the_limit() {
        let ids: Vec<HostId> = (0..=MAX_JUMP_DEPTH + 1).map(|_| HostId::new()).collect();
        let hosts: Vec<Host> = ids
            .iter()
            .enumerate()
            .map(|(index, id)| host_with_jump(*id, ids.get(index + 1).copied()))
            .collect();
        let manager = manager_with_hosts(hosts);

        let error = manager.inner.jump_chain(ids[0]).expect_err("demasiados saltos");
        assert!(error.to_string().contains("máximo"), "mensaje inesperado: {error}");
    }

    #[test]
    fn jump_chain_reports_a_missing_bastion() {
        let target = HostId::new();
        let manager = manager_with_hosts(vec![host_with_jump(target, Some(HostId::new()))]);

        let error = manager.inner.jump_chain(target).expect_err("falta el bastión");
        assert!(error.to_string().contains("no existe"), "mensaje inesperado: {error}");
    }
}

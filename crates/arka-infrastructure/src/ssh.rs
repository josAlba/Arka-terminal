use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use anyhow::{bail, Context, Result};
use arka_application::RemoteAuth;
use russh::keys::{
    agent::client::{AgentClient, AgentStream},
    known_hosts::{check_known_hosts_path, known_host_keys_path, learn_known_hosts_path},
    HashAlg, PublicKey, PublicKeyOrCertificate,
};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    auth_prompt::{AuthPromptDetails, AuthPromptField, AuthPromptResponse, AuthPrompter},
    host_key_prompt::{HostKeyChallenge, HostKeyDecision, HostKeyPrompter, HostKeyStatus},
};

/// Environment variable that selects how server host keys are verified.
const HOST_KEY_POLICY_ENV: &str = "ARKA_SSH_HOST_KEY_POLICY";

/// Upper bound for opening the TCP connection and completing authentication.
///
/// Shared by the multiplexed manager and the short-lived metrics fallback so
/// both give up with the same deadline instead of waiting forever on a silent
/// network path (ARK-010).
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// How `ClientHandler` treats a server host key during the SSH handshake.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum HostKeyPolicy {
    /// Only accept keys already present in `~/.ssh/known_hosts`.
    Strict,
    /// Trust on first use: learn unknown hosts, reject changed keys.
    #[default]
    Tofu,
    /// Accept anything (development only).
    Insecure,
}

impl HostKeyPolicy {
    /// Parses a policy name. Values are case-insensitive and trimmed.
    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "strict" => Ok(Self::Strict),
            "tofu" => Ok(Self::Tofu),
            "insecure" => Ok(Self::Insecure),
            other => Err(format!(
                "valor inválido para {HOST_KEY_POLICY_ENV}: '{other}' (use strict, tofu o insecure)"
            )),
        }
    }

    /// Reads the policy from the environment, defaulting to `tofu`.
    fn from_env() -> Self {
        match std::env::var(HOST_KEY_POLICY_ENV) {
            Ok(raw) => match Self::parse(&raw) {
                Ok(policy) => policy,
                Err(reason) => {
                    eprintln!("advertencia: {reason}; se usará 'tofu'");
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        }
    }
}

/// Result of evaluating a server key against the configured policy.
#[derive(Debug, PartialEq, Eq)]
enum HostKeyOutcome {
    Accepted,
    AcceptedInsecure,
    Rejected(String),
}

/// Default `known_hosts` location: `$HOME/.ssh/known_hosts`.
fn default_known_hosts_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".ssh").join("known_hosts"))
}

/// SHA-256 fingerprint of an offered host key, formatted as `SHA256:<base64>`.
///
/// A fingerprint is public information: unlike key material it is safe to show
/// so the user can compare the offered key with their own records.
fn host_key_fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// Applies `policy` to `key`, learning it for TOFU when appropriate.
///
/// `known_hosts` is the path to the `known_hosts` file. This is a separate
/// parameter so tests can use a temporary file instead of the real one.
///
/// When `prompter` is present, TOFU asks before learning an unknown key or
/// replacing a changed one; without it, the historical auto-learn behaviour is
/// preserved (unit tests, headless runs). `Strict` never prompts.
fn verify_host_key(
    policy: HostKeyPolicy,
    host: &str,
    port: u16,
    key: &PublicKey,
    known_hosts: Option<&Path>,
    prompter: Option<&dyn HostKeyPrompter>,
) -> HostKeyOutcome {
    if policy == HostKeyPolicy::Insecure {
        eprintln!(
            "advertencia: {HOST_KEY_POLICY_ENV}=insecure no verifica la clave de {host}:{port}; uso solo para desarrollo"
        );
        return HostKeyOutcome::AcceptedInsecure;
    }

    let fingerprint = host_key_fingerprint(key);

    let Some(path) = known_hosts else {
        return HostKeyOutcome::Rejected(format!(
            "no se pudo localizar ~/.ssh/known_hosts (falta HOME): no se puede verificar la host key de {host}:{port} (huella {fingerprint}); defina HOME o use {HOST_KEY_POLICY_ENV}=insecure solo en desarrollo"
        ));
    };
    let path_label = path.display().to_string();

    match check_known_hosts_path(host, port, key, path) {
        Ok(true) => HostKeyOutcome::Accepted,
        Ok(false) if policy == HostKeyPolicy::Strict => HostKeyOutcome::Rejected(format!(
            "host key desconocida para {host}:{port} (política strict, huella {fingerprint}): no está en {path_label}"
        )),
        Ok(false) => {
            let Some(prompter) = prompter else {
                return learn_unknown_host(host, port, key, &fingerprint, path);
            };
            let challenge = HostKeyChallenge {
                host: host.to_string(),
                port,
                fingerprint: fingerprint.clone(),
                status: HostKeyStatus::Unknown,
                known_hosts_path: path_label.clone(),
            };
            match prompter.prompt(challenge) {
                HostKeyDecision::Accept => learn_unknown_host(host, port, key, &fingerprint, path),
                HostKeyDecision::Reject => HostKeyOutcome::Rejected(format!(
                    "host key desconocida para {host}:{port} (huella {fingerprint}) y el usuario rechazó confiar en ella; no se modificó {path_label}"
                )),
            }
        }
        Err(error) => {
            let changed = matches!(error, russh::keys::Error::KeyChanged { .. });
            if changed && policy == HostKeyPolicy::Tofu {
                if let Some(prompter) = prompter {
                    let challenge = HostKeyChallenge {
                        host: host.to_string(),
                        port,
                        fingerprint: fingerprint.clone(),
                        status: HostKeyStatus::Changed,
                        known_hosts_path: path_label.clone(),
                    };
                    return match prompter.prompt(challenge) {
                        HostKeyDecision::Accept => {
                            match replace_known_host_key(host, port, key, path) {
                                Ok(()) => HostKeyOutcome::Accepted,
                                Err(detail) => HostKeyOutcome::Rejected(format!(
                                    "no se pudo actualizar la host key de {host}:{port} (huella {fingerprint}) en {path_label}: {detail}"
                                )),
                            }
                        }
                        HostKeyDecision::Reject => HostKeyOutcome::Rejected(format!(
                            "la host key de {host}:{port} cambió (huella {fingerprint}) y el usuario rechazó actualizarla en {path_label}"
                        )),
                    };
                }
            }
            HostKeyOutcome::Rejected(format!(
                "la host key de {host}:{port} (huella {fingerprint}) no coincide con {path_label}: {error}"
            ))
        }
    }
}

/// Learns a previously unknown key, reporting a Spanish reason on failure.
fn learn_unknown_host(
    host: &str,
    port: u16,
    key: &PublicKey,
    fingerprint: &str,
    path: &Path,
) -> HostKeyOutcome {
    match learn_known_hosts_path(host, port, key, path) {
        Ok(()) => HostKeyOutcome::Accepted,
        Err(error) => HostKeyOutcome::Rejected(format!(
            "no se pudo guardar la host key de {host}:{port} (huella {fingerprint}) en {}: {error}",
            path.display()
        )),
    }
}

/// Rewrites `path` without the entries recorded for `host`, then learns `key`.
///
/// Only whole lines whose numbers came from [`known_host_keys_path`] are
/// removed, so unrelated hosts, comments and other algorithms are preserved.
fn replace_known_host_key(
    host: &str,
    port: u16,
    key: &PublicKey,
    path: &Path,
) -> Result<(), String> {
    let recorded = known_host_keys_path(host, port, path).map_err(|error| error.to_string())?;
    let stale: Vec<usize> = recorded.iter().map(|(line, _)| *line).collect();

    if !stale.is_empty() {
        let content = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        let kept: String = content
            .lines()
            .enumerate()
            .filter(|(index, _)| !stale.contains(&(index + 1)))
            .map(|(_, line)| format!("{line}\n"))
            .collect();
        std::fs::write(path, kept).map_err(|error| error.to_string())?;
    }

    learn_known_hosts_path(host, port, key, path).map_err(|error| error.to_string())
}

/// Identifies one remote-forward route: the SSH endpoint plus the address the
/// server was asked to listen on.
///
/// The server reports the requested `connected_address:connected_port` when it
/// opens a `forwarded-tcpip` channel, so the client can pick the rule (and its
/// local target) that owns that channel.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ForwardRouteKey {
    pub host: String,
    pub port: u16,
    pub bind_address: String,
    pub bind_port: u16,
}

impl ForwardRouteKey {
    pub(crate) fn new(
        host: impl Into<String>,
        port: u16,
        bind_address: impl Into<String>,
        bind_port: u16,
    ) -> Self {
        Self { host: host.into(), port, bind_address: bind_address.into(), bind_port }
    }
}

/// A channel the server opened for a remote forward (`forwarded-tcpip`).
pub(crate) struct ForwardedChannel {
    pub channel: russh::Channel<russh::client::Msg>,
}

/// Sender half used by the client handler to deliver forwarded channels to the
/// port-forwarder runtime.
pub(crate) type ForwardedSender = tokio::sync::mpsc::UnboundedSender<ForwardedChannel>;

/// Process-wide registry of remote-forward routes.
///
/// The handler attached to a live session is created at connect time, before a
/// forwarder may exist. Routing through this shared registry lets a rule
/// registered later receive server-initiated channels without reconnecting.
#[derive(Default)]
pub(crate) struct ForwardRoutes {
    routes: Mutex<HashMap<ForwardRouteKey, ForwardedSender>>,
}

impl ForwardRoutes {
    /// Registers `sender` for `key`, returning `false` when the route already
    /// exists. A second rule for the same remote endpoint must not steal the
    /// first rule's channels.
    pub(crate) fn register(&self, key: ForwardRouteKey, sender: ForwardedSender) -> bool {
        let mut routes = match self.routes.lock() {
            Ok(routes) => routes,
            Err(poisoned) => poisoned.into_inner(),
        };
        if routes.contains_key(&key) {
            return false;
        }
        routes.insert(key, sender);
        true
    }

    /// Removes the route for `key`, returning its sender when it was present.
    pub(crate) fn unregister(&self, key: &ForwardRouteKey) -> Option<ForwardedSender> {
        let mut routes = match self.routes.lock() {
            Ok(routes) => routes,
            Err(poisoned) => poisoned.into_inner(),
        };
        routes.remove(key)
    }

    /// Returns a clone of the sender registered for `key`, if any.
    pub(crate) fn sender_for(&self, key: &ForwardRouteKey) -> Option<ForwardedSender> {
        let routes = match self.routes.lock() {
            Ok(routes) => routes,
            Err(poisoned) => poisoned.into_inner(),
        };
        routes.get(key).cloned()
    }
}

/// Shared registry instance used by every `ClientHandler`.
static FORWARD_ROUTES: OnceLock<Arc<ForwardRoutes>> = OnceLock::new();

pub(crate) fn forward_routes() -> Arc<ForwardRoutes> {
    Arc::clone(FORWARD_ROUTES.get_or_init(|| Arc::new(ForwardRoutes::default())))
}

/// Minimal russh client handler that enforces the host key policy and records
/// a user-readable rejection reason for `connect`.
pub(crate) struct ClientHandler {
    host: String,
    port: u16,
    policy: HostKeyPolicy,
    rejection: Arc<Mutex<Option<String>>>,
    prompter: Option<Arc<dyn HostKeyPrompter>>,
    routes: Arc<ForwardRoutes>,
}

impl ClientHandler {
    fn new(
        host: impl Into<String>,
        port: u16,
        policy: HostKeyPolicy,
        rejection: Arc<Mutex<Option<String>>>,
        prompter: Option<Arc<dyn HostKeyPrompter>>,
        routes: Arc<ForwardRoutes>,
    ) -> Self {
        Self { host: host.into(), port, policy, rejection, prompter, routes }
    }

    fn reject(&self, reason: String) {
        if let Ok(mut slot) = self.rejection.lock() {
            *slot = Some(reason);
        }
    }
}

impl russh::client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let public_key = server_public_key.public_key();
        let known_hosts = default_known_hosts_path();
        let host = self.host.clone();
        let port = self.port;
        let policy = self.policy;
        let prompter = self.prompter.clone();

        // The prompt blocks until the user (or the timeout) answers, so it must
        // never run on a tokio worker thread.
        let verified = tokio::task::spawn_blocking(move || {
            verify_host_key(
                policy,
                &host,
                port,
                &public_key,
                known_hosts.as_deref(),
                prompter.as_deref(),
            )
        })
        .await;

        match verified {
            Ok(HostKeyOutcome::Accepted | HostKeyOutcome::AcceptedInsecure) => Ok(true),
            Ok(HostKeyOutcome::Rejected(reason)) => {
                self.reject(reason);
                Ok(false)
            }
            Err(_join_error) => {
                self.reject(
                    "la verificación de la host key terminó inesperadamente; conexión rechazada"
                        .to_string(),
                );
                Ok(false)
            }
        }
    }

    /// Routes a server-initiated `forwarded-tcpip` channel to the rule that
    /// requested it.
    ///
    /// Without a registered route the historical behaviour is preserved: the
    /// channel is accepted and dropped. With a route, the channel travels over
    /// the port-forwarder's channel to a worker that connects it to the local
    /// target.
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<russh::client::Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        let Ok(bind_port) = u16::try_from(connected_port) else {
            reply.accept().await;
            return Ok(());
        };

        let key = ForwardRouteKey::new(
            self.host.as_str(),
            self.port,
            connected_address,
            bind_port,
        );
        let sender = self.routes.sender_for(&key);
        reply.accept().await;
        if let Some(sender) = sender {
            let _ = sender.send(ForwardedChannel { channel });
        }
        Ok(())
    }
}

pub(crate) type ClientSession = russh::client::Handle<ClientHandler>;

/// Boxed agent client: the transport is platform-specific, but boxing keeps
/// `authenticate_with_agent` portable.
type Agent = AgentClient<Box<dyn AgentStream + Send + Unpin>>;

/// Opens a connection to the running SSH agent through `SSH_AUTH_SOCK`.
#[cfg(unix)]
async fn connect_agent() -> Result<Agent> {
    let agent = AgentClient::connect_env()
        .await
        .map_err(|error| anyhow::anyhow!(describe_agent_connect_error(&error)))?;
    Ok(agent.dynamic())
}

/// Agent auth needs a Unix socket; other targets report a clear error instead
/// of failing to compile.
#[cfg(not(unix))]
async fn connect_agent() -> Result<Agent> {
    bail!("la autenticación con agente SSH requiere un sistema Unix con SSH_AUTH_SOCK")
}

/// Maps a failure to open the agent to a user-facing Spanish message.
fn describe_agent_connect_error(error: &russh::keys::Error) -> String {
    match error {
        russh::keys::Error::EnvVar("SSH_AUTH_SOCK") => {
            "no se encontró SSH_AUTH_SOCK: inicie ssh-agent (eval \"$(ssh-agent -s)\") o exporte SSH_AUTH_SOCK".to_string()
        }
        russh::keys::Error::BadAuthSock => {
            "SSH_AUTH_SOCK apunta a un socket inexistente: reinicie ssh-agent".to_string()
        }
        russh::keys::Error::IO(_) => {
            format!("no se pudo conectar al agente SSH en SSH_AUTH_SOCK: {error}")
        }
        other => format!("fallo del agente SSH: {other}"),
    }
}

/// Builds the message shown when the agent offered identities but none were
/// accepted. Only counts are reported, never key material.
fn describe_agent_rejection(
    hostname: &str,
    username: &str,
    offered: usize,
    sign_failures: usize,
) -> String {
    if sign_failures == 0 {
        format!(
            "el agente SSH ofreció {offered} identidad(es), pero {hostname} rechazó todas para {username}"
        )
    } else {
        format!(
            "el agente SSH no pudo firmar con {sign_failures} de {offered} identidad(es) y {hostname} rechazó el resto para {username}"
        )
    }
}

/// Authenticates by offering every identity loaded in the SSH agent.
///
/// Private keys never leave the agent: this side only receives signatures, so
/// no key is read from disk. An individual signing failure is treated as that
/// identity being unusable and the next one is tried.
async fn authenticate_with_agent(
    session: &mut ClientSession,
    hostname: &str,
    username: &str,
) -> Result<()> {
    let mut agent = connect_agent().await?;

    let identities = agent.request_identities().await.map_err(|error| {
        anyhow::anyhow!("no se pudieron listar las identidades del agente SSH: {error}")
    })?;

    if identities.is_empty() {
        bail!("el agente SSH no tiene identidades cargadas: añada una clave con ssh-add");
    }

    let offered = identities.len();
    let hash = session.best_supported_rsa_hash().await?.flatten();
    let mut sign_failures = 0usize;

    for identity in &identities {
        let key = identity.public_key().into_owned();
        match session.authenticate_publickey_with(username, key, hash, &mut agent).await {
            Ok(result) if result.success() => return Ok(()),
            Ok(_) => {}
            Err(_) => sign_failures += 1,
        }
    }

    bail!(describe_agent_rejection(hostname, username, offered, sign_failures))
}

/// Maximum number of keyboard-interactive rounds accepted before giving up.
///
/// A normal 2FA exchange needs one or two; the bound only stops a misbehaving
/// server from looping forever.
const MAX_INTERACTIVE_ROUNDS: usize = 8;

/// Result of one keyboard-interactive authentication attempt.
enum InteractiveOutcome {
    Success,
    Rejected,
}

/// Maps a russh prompt list into the UI-facing description.
///
/// Only the server text and the echo hint are carried: prompts never contain
/// the user's answers.
fn auth_prompt_details(
    host_label: &str,
    name: String,
    instructions: String,
    prompts: &[russh::client::Prompt],
) -> AuthPromptDetails {
    AuthPromptDetails {
        host_label: host_label.to_string(),
        name,
        instructions,
        prompts: prompts
            .iter()
            .map(|prompt| AuthPromptField { label: prompt.prompt.clone(), echo: prompt.echo })
            .collect(),
    }
}

/// Runs the blocking prompter on the blocking pool.
///
/// The prompt waits for a human (up to [`crate::auth_prompt::AUTH_PROMPT_TIMEOUT`]),
/// so it must never occupy a tokio worker thread.
async fn prompt_in_background(
    prompter: Arc<dyn AuthPrompter>,
    details: AuthPromptDetails,
) -> Result<Option<AuthPromptResponse>> {
    tokio::task::spawn_blocking(move || prompter.prompt(details)).await.map_err(|_| {
        anyhow::anyhow!("el diálogo de autenticación interactiva terminó inesperadamente")
    })
}

/// Completes keyboard-interactive authentication, asking the UI for answers.
///
/// The answers never reach a log: they go from the registry straight into the
/// russh response. A cancel, timeout or missing prompter aborts with a Spanish
/// error so the user knows the connection was not silently rejected.
async fn authenticate_keyboard_interactive(
    session: &mut ClientSession,
    host_label: &str,
    username: &str,
    prompter: Option<Arc<dyn AuthPrompter>>,
) -> Result<InteractiveOutcome> {
    use russh::client::KeyboardInteractiveAuthResponse;

    let mut response =
        session.authenticate_keyboard_interactive_start(username, None::<String>).await?;

    for _round in 0..MAX_INTERACTIVE_ROUNDS {
        match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(InteractiveOutcome::Success),
            KeyboardInteractiveAuthResponse::Failure { .. } => {
                return Ok(InteractiveOutcome::Rejected);
            }
            KeyboardInteractiveAuthResponse::InfoRequest { name, instructions, prompts } => {
                if prompts.is_empty() {
                    // Banner-only request: acknowledge it without asking anything.
                    response =
                        session.authenticate_keyboard_interactive_respond(Vec::new()).await?;
                    continue;
                }
                let Some(prompter) = prompter.clone() else {
                    bail!(
                        "el servidor {host_label} solicita autenticación interactiva (OTP o 2FA) y no hay una interfaz disponible para responder"
                    );
                };
                let details = auth_prompt_details(host_label, name, instructions, &prompts);
                let Some(answer) = prompt_in_background(prompter, details).await? else {
                    bail!(
                        "la autenticación interactiva de {username}@{host_label} se canceló o superó el tiempo límite"
                    );
                };
                if answer.answers.len() != prompts.len() {
                    bail!(
                        "la respuesta interactiva de {username}@{host_label} no coincide con los {} campo(s) solicitados",
                        prompts.len()
                    );
                }
                let answers: Vec<String> =
                    answer.answers.iter().map(|answer| answer.to_string()).collect();
                response = session.authenticate_keyboard_interactive_respond(answers).await?;
            }
        }
    }

    bail!("el servidor {host_label} pidió demasiadas rondas de autenticación interactiva")
}

/// Connects and authenticates. Shared by the interactive shell and the metrics
/// probe, so both use exactly the same auth path.
///
/// This wrapper keeps the historical signature; keyboard-interactive callers use
/// [`connect_with_prompters`].
pub(crate) async fn connect(
    hostname: &str,
    port: u16,
    username: &str,
    auth: &RemoteAuth,
    prompter: Option<Arc<dyn HostKeyPrompter>>,
) -> Result<ClientSession> {
    connect_with_prompters(hostname, port, username, auth, prompter, None).await
}

/// Connects and authenticates, optionally answering interactive challenges.
///
/// `auth_prompter` is required for servers that ask for a password, OTP or 2FA
/// token through keyboard-interactive. Without it those challenges fail closed
/// with a Spanish explanation.
pub(crate) async fn connect_with_prompters(
    hostname: &str,
    port: u16,
    username: &str,
    auth: &RemoteAuth,
    prompter: Option<Arc<dyn HostKeyPrompter>>,
    auth_prompter: Option<Arc<dyn AuthPrompter>>,
) -> Result<ClientSession> {
    connect_maybe_stream(
        hostname,
        port,
        username,
        auth,
        prompter,
        auth_prompter,
        None::<tokio::net::TcpStream>,
    )
    .await
}

/// Connects and authenticates over an already established byte stream.
///
/// Used by ProxyJump: the stream is a `direct-tcpip` channel opened on the jump
/// host, so the target's SSH handshake travels inside the bastion's transport.
/// Host-key verification still runs against the target's own `hostname:port`
/// and `known_hosts` entry.
pub(crate) async fn connect_over_stream<S>(
    hostname: &str,
    port: u16,
    username: &str,
    auth: &RemoteAuth,
    prompter: Option<Arc<dyn HostKeyPrompter>>,
    auth_prompter: Option<Arc<dyn AuthPrompter>>,
    stream: S,
) -> Result<ClientSession>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    connect_maybe_stream(hostname, port, username, auth, prompter, auth_prompter, Some(stream))
        .await
}

/// Shared handshake/auth path for a direct TCP connection and a tunneled one.
async fn connect_maybe_stream<S>(
    hostname: &str,
    port: u16,
    username: &str,
    auth: &RemoteAuth,
    prompter: Option<Arc<dyn HostKeyPrompter>>,
    auth_prompter: Option<Arc<dyn AuthPrompter>>,
    stream: Option<S>,
) -> Result<ClientSession>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let config = Arc::new(russh::client::Config {
        inactivity_timeout: Some(Duration::from_secs(90)),
        ..Default::default()
    });

    let rejection = Arc::new(Mutex::new(None));
    let handler = ClientHandler::new(
        hostname,
        port,
        HostKeyPolicy::from_env(),
        Arc::clone(&rejection),
        prompter,
        forward_routes(),
    );

    let connected = match stream {
        Some(stream) => russh::client::connect_stream(config, stream, handler).await,
        None => russh::client::connect(config, (hostname, port), handler).await,
    };

    let mut session = match connected {
        Ok(session) => session,
        Err(error) => {
            let reason = rejection.lock().ok().and_then(|slot| slot.clone());
            let context = format!("no se pudo conectar a {hostname}:{port}");
            return Err(match reason {
                Some(reason) => anyhow::Error::new(error).context(format!("{context}: {reason}")),
                None => anyhow::Error::new(error).context(context),
            });
        }
    };

    let host_label = format!("{username}@{hostname}:{port}");
    let mut primary_error: Option<anyhow::Error> = None;
    let primary_success = match auth {
        RemoteAuth::Password(password) => {
            session.authenticate_password(username, password.as_str()).await?.success()
        }
        RemoteAuth::PrivateKey { path } => {
            let path = expand_tilde(path);
            let key_pair = russh::keys::load_secret_key(&path, None)
                .with_context(|| format!("no se pudo leer la clave {}", path.display()))?;
            let hash = session.best_supported_rsa_hash().await?.flatten();
            let key = russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key_pair), hash);
            session.authenticate_publickey(username, key).await?.success()
        }
        RemoteAuth::Agent => {
            match authenticate_with_agent(&mut session, hostname, username).await {
                Ok(()) => true,
                Err(error) => {
                    // Keep the agent-specific reason in case keyboard-interactive is
                    // not offered either.
                    primary_error = Some(error);
                    false
                }
            }
        }
    };

    if primary_success {
        return Ok(session);
    }

    // A failed primary method may be a 2FA flow where the server now expects
    // keyboard-interactive answers (password + OTP, challenge questions).
    match authenticate_keyboard_interactive(&mut session, &host_label, username, auth_prompter)
        .await
    {
        Ok(InteractiveOutcome::Success) => return Ok(session),
        Ok(InteractiveOutcome::Rejected) => {}
        Err(error) => return Err(error),
    }

    if let Some(error) = primary_error {
        return Err(error);
    }
    bail!("autenticación SSH rechazada para {username}@{hostname}")
}

pub(crate) fn expand_tilde(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Public test fixtures: two distinct ed25519 host keys. Only public key
    // material is used, so nothing sensitive is handled here.
    const KEY_A: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ";
    const KEY_B: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIA6rWI3G2sz07DnfFlrouTcysQlj2P+jpNSOEWD9OJ3X";

    fn test_key(base64: &str) -> PublicKey {
        russh::keys::parse_public_key_base64(base64).expect("fixture must be a valid public key")
    }

    /// SHA-256 fingerprint as `SHA256:<base64>`, computed from the fixture key.
    fn sha256_fingerprint(key: &PublicKey) -> String {
        key.fingerprint(HashAlg::Sha256).to_string()
    }

    /// Temporary directory removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let unique = format!(
                "arka-ssh-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock before epoch")
                    .as_nanos()
            );
            let path = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn known_hosts(&self) -> PathBuf {
            self.0.join("known_hosts")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `verify_host_key` without a prompter, for the pre-existing TOFU tests.
    fn verify(
        policy: HostKeyPolicy,
        host: &str,
        port: u16,
        key: &PublicKey,
        known_hosts: Option<&Path>,
    ) -> HostKeyOutcome {
        verify_host_key(policy, host, port, key, known_hosts, None)
    }

    #[test]
    fn parses_host_key_policy_values() {
        assert_eq!(HostKeyPolicy::parse("strict"), Ok(HostKeyPolicy::Strict));
        assert_eq!(HostKeyPolicy::parse("tofu"), Ok(HostKeyPolicy::Tofu));
        assert_eq!(HostKeyPolicy::parse("insecure"), Ok(HostKeyPolicy::Insecure));
        assert_eq!(HostKeyPolicy::parse(" TOFU "), Ok(HostKeyPolicy::Tofu));
    }

    #[test]
    fn rejects_unknown_host_key_policy_value() {
        assert!(HostKeyPolicy::parse("trust-me").is_err());
    }

    #[test]
    fn default_policy_is_tofu() {
        assert_eq!(HostKeyPolicy::default(), HostKeyPolicy::Tofu);
    }

    #[test]
    fn strict_rejects_unknown_host() {
        let dir = TempDir::new("strict-unknown");
        let key = test_key(KEY_A);

        match verify(HostKeyPolicy::Strict, "example.com", 2222, &key, Some(&dir.known_hosts())) {
            HostKeyOutcome::Rejected(reason) => {
                assert!(reason.contains("strict"));
                assert!(reason.contains("SHA256:"), "missing fingerprint: {reason}");
                assert!(
                    reason.contains(&sha256_fingerprint(&key)),
                    "fingerprint does not match offered key: {reason}"
                );
            }
            other => panic!("expected rejection, got {other:?}"),
        }
    }

    #[test]
    fn strict_accepts_previously_learned_key() {
        let dir = TempDir::new("strict-learned");
        let path = dir.known_hosts();
        let key = test_key(KEY_A);
        learn_known_hosts_path("example.com", 2222, &key, &path).expect("learn key");

        assert_eq!(
            verify(HostKeyPolicy::Strict, "example.com", 2222, &key, Some(&path)),
            HostKeyOutcome::Accepted
        );
    }

    #[test]
    fn strict_rejects_changed_key() {
        let dir = TempDir::new("strict-changed");
        let path = dir.known_hosts();
        let stored = test_key(KEY_A);
        let offered = test_key(KEY_B);
        learn_known_hosts_path("example.com", 2222, &stored, &path).expect("learn key");

        match verify(HostKeyPolicy::Strict, "example.com", 2222, &offered, Some(&path)) {
            HostKeyOutcome::Rejected(reason) => {
                assert!(reason.contains("SHA256:"), "missing fingerprint: {reason}");
                assert!(
                    reason.contains(&sha256_fingerprint(&offered)),
                    "fingerprint does not match offered key: {reason}"
                );
                assert!(
                    !reason.contains(&sha256_fingerprint(&stored)),
                    "reason must not show the stored key's fingerprint: {reason}"
                );
            }
            other => panic!("expected rejection, got {other:?}"),
        }
    }

    #[test]
    fn tofu_learns_unknown_host_then_accepts_match_and_rejects_change() {
        let dir = TempDir::new("tofu-roundtrip");
        let path = dir.known_hosts();
        let key_a = test_key(KEY_A);
        let key_b = test_key(KEY_B);

        // Empty (missing) file behaves as an unknown host: TOFU learns it.
        assert_eq!(
            verify(HostKeyPolicy::Tofu, "example.com", 2222, &key_a, Some(&path)),
            HostKeyOutcome::Accepted
        );
        assert!(
            check_known_hosts_path("example.com", 2222, &key_a, &path).expect("check known hosts")
        );

        // A subsequent connection with the same key is accepted.
        assert_eq!(
            verify(HostKeyPolicy::Tofu, "example.com", 2222, &key_a, Some(&path)),
            HostKeyOutcome::Accepted
        );

        // A different key for the same host is a changed key: reject with the
        // fingerprint so the user can compare it out of band.
        match verify(HostKeyPolicy::Tofu, "example.com", 2222, &key_b, Some(&path)) {
            HostKeyOutcome::Rejected(reason) => {
                assert!(reason.contains("SHA256:"), "missing fingerprint: {reason}");
                assert!(
                    reason.contains(&sha256_fingerprint(&key_b)),
                    "fingerprint does not match offered key: {reason}"
                );
            }
            other => panic!("expected rejection, got {other:?}"),
        }
    }

    #[test]
    fn tofu_reports_fingerprint_when_learning_fails() {
        let dir = TempDir::new("tofu-learn-fail");
        // A regular file where the parent directory should be makes both the
        // lookup miss and `learn_known_hosts_path` fail.
        let blocker = dir.0.join("blocker");
        std::fs::write(&blocker, b"").expect("create blocker file");
        let path = blocker.join("known_hosts");
        let key = test_key(KEY_A);

        match verify(HostKeyPolicy::Tofu, "example.com", 2222, &key, Some(&path)) {
            HostKeyOutcome::Rejected(reason) => {
                assert!(reason.contains("no se pudo guardar"), "unexpected reason: {reason}");
                assert!(reason.contains("SHA256:"), "missing fingerprint: {reason}");
                assert!(
                    reason.contains(&sha256_fingerprint(&key)),
                    "fingerprint does not match offered key: {reason}"
                );
            }
            other => panic!("expected rejection, got {other:?}"),
        }
    }

    #[test]
    fn insecure_accepts_unknown_host() {
        assert_eq!(
            verify(HostKeyPolicy::Insecure, "example.com", 2222, &test_key(KEY_A), None),
            HostKeyOutcome::AcceptedInsecure
        );
    }

    #[test]
    fn missing_known_hosts_location_rejects_when_not_insecure() {
        assert!(matches!(
            verify(HostKeyPolicy::Strict, "example.com", 2222, &test_key(KEY_A), None),
            HostKeyOutcome::Rejected(reason) if reason.contains("HOME")
        ));
    }

    #[test]
    fn agent_connect_error_mentions_missing_env_var() {
        let message = describe_agent_connect_error(&russh::keys::Error::EnvVar("SSH_AUTH_SOCK"));
        assert!(message.contains("SSH_AUTH_SOCK"));
        assert!(message.contains("ssh-agent"));
    }

    #[test]
    fn agent_connect_error_mentions_stale_socket() {
        let message = describe_agent_connect_error(&russh::keys::Error::BadAuthSock);
        assert!(message.contains("SSH_AUTH_SOCK"));
        assert!(message.contains("socket"));
    }

    #[test]
    fn agent_rejection_reports_offered_count_without_key_material() {
        let message = describe_agent_rejection("example.com", "alice", 3, 0);
        assert!(message.contains("example.com"));
        assert!(message.contains("alice"));
        assert!(message.contains("3 identidad"));
        assert!(!message.contains("ssh-ed25519"));
    }

    #[test]
    fn agent_rejection_reports_signing_failures() {
        let message = describe_agent_rejection("example.com", "alice", 2, 1);
        assert!(message.contains("firmar"));
        assert!(message.contains("1 de 2"));
    }

    /// Test double that records every challenge and answers with a fixed
    /// decision, so the tests can assert both the decision and the prompt copy.
    struct FakePrompter {
        decision: HostKeyDecision,
        calls: Mutex<usize>,
        seen: Mutex<Vec<HostKeyChallenge>>,
    }

    impl FakePrompter {
        fn new(decision: HostKeyDecision) -> Self {
            Self { decision, calls: Mutex::new(0), seen: Mutex::new(Vec::new()) }
        }

        fn calls(&self) -> usize {
            *self.calls.lock().expect("contador del fake")
        }

        fn challenges(&self) -> Vec<HostKeyChallenge> {
            self.seen.lock().expect("challenges del fake").clone()
        }
    }

    impl HostKeyPrompter for FakePrompter {
        fn prompt(&self, challenge: HostKeyChallenge) -> HostKeyDecision {
            *self.calls.lock().expect("contador del fake") += 1;
            self.seen.lock().expect("challenges del fake").push(challenge);
            self.decision
        }
    }

    #[test]
    fn tofu_prompter_accepts_and_learns_an_unknown_key() {
        let dir = TempDir::new("prompt-unknown-accept");
        let path = dir.known_hosts();
        let key = test_key(KEY_A);
        let prompter = FakePrompter::new(HostKeyDecision::Accept);

        assert_eq!(
            verify_host_key(
                HostKeyPolicy::Tofu,
                "example.com",
                2222,
                &key,
                Some(&path),
                Some(&prompter),
            ),
            HostKeyOutcome::Accepted
        );
        assert!(check_known_hosts_path("example.com", 2222, &key, &path).expect("check"));

        let challenges = prompter.challenges();
        assert_eq!(challenges.len(), 1);
        assert_eq!(challenges[0].status, HostKeyStatus::Unknown);
        assert_eq!(challenges[0].host, "example.com");
        assert_eq!(challenges[0].port, 2222);
        assert_eq!(challenges[0].fingerprint, sha256_fingerprint(&key));
        assert_eq!(challenges[0].known_hosts_path, path.display().to_string());
    }

    #[test]
    fn tofu_prompter_rejects_and_does_not_learn_an_unknown_key() {
        let dir = TempDir::new("prompt-unknown-reject");
        let path = dir.known_hosts();
        let key = test_key(KEY_A);
        let prompter = FakePrompter::new(HostKeyDecision::Reject);

        match verify_host_key(
            HostKeyPolicy::Tofu,
            "example.com",
            2222,
            &key,
            Some(&path),
            Some(&prompter),
        ) {
            HostKeyOutcome::Rejected(reason) => {
                assert!(reason.contains("rechazó"), "motivo inesperado: {reason}");
                assert!(reason.contains(&sha256_fingerprint(&key)), "falta la huella: {reason}");
            }
            other => panic!("expected rejection, got {other:?}"),
        }
        assert!(
            !check_known_hosts_path("example.com", 2222, &key, &path).expect("check"),
            "rechazar no debe escribir known_hosts"
        );
    }

    #[test]
    fn tofu_prompter_accepts_and_replaces_a_changed_key() {
        let dir = TempDir::new("prompt-changed-accept");
        let path = dir.known_hosts();
        let stored = test_key(KEY_A);
        let offered = test_key(KEY_B);
        learn_known_hosts_path("example.com", 2222, &stored, &path).expect("learn stored");
        let prompter = FakePrompter::new(HostKeyDecision::Accept);

        assert_eq!(
            verify_host_key(
                HostKeyPolicy::Tofu,
                "example.com",
                2222,
                &offered,
                Some(&path),
                Some(&prompter),
            ),
            HostKeyOutcome::Accepted
        );
        assert!(
            check_known_hosts_path("example.com", 2222, &offered, &path).expect("check"),
            "la clave nueva debe quedar guardada"
        );
        assert_eq!(prompter.challenges()[0].status, HostKeyStatus::Changed);
    }

    #[test]
    fn tofu_prompter_rejects_and_keeps_the_changed_key() {
        let dir = TempDir::new("prompt-changed-reject");
        let path = dir.known_hosts();
        let stored = test_key(KEY_A);
        let offered = test_key(KEY_B);
        learn_known_hosts_path("example.com", 2222, &stored, &path).expect("learn stored");
        let prompter = FakePrompter::new(HostKeyDecision::Reject);

        match verify_host_key(
            HostKeyPolicy::Tofu,
            "example.com",
            2222,
            &offered,
            Some(&path),
            Some(&prompter),
        ) {
            HostKeyOutcome::Rejected(reason) => {
                assert!(reason.contains("rechazó"), "motivo inesperado: {reason}");
            }
            other => panic!("expected rejection, got {other:?}"),
        }
        assert!(
            check_known_hosts_path("example.com", 2222, &stored, &path).expect("check"),
            "rechazar no debe tocar known_hosts"
        );
    }

    #[test]
    fn strict_never_asks_the_prompter() {
        let dir = TempDir::new("strict-no-prompt");
        let path = dir.known_hosts();
        let stored = test_key(KEY_A);
        let offered = test_key(KEY_B);
        let prompter = FakePrompter::new(HostKeyDecision::Accept);

        // Unknown host: strict rejects without prompting.
        assert!(matches!(
            verify_host_key(
                HostKeyPolicy::Strict,
                "example.com",
                2222,
                &stored,
                Some(&path),
                Some(&prompter),
            ),
            HostKeyOutcome::Rejected(_)
        ));

        // Changed key: strict rejects without prompting too.
        learn_known_hosts_path("example.com", 2222, &stored, &path).expect("learn stored");
        assert!(matches!(
            verify_host_key(
                HostKeyPolicy::Strict,
                "example.com",
                2222,
                &offered,
                Some(&path),
                Some(&prompter),
            ),
            HostKeyOutcome::Rejected(_)
        ));

        assert_eq!(prompter.calls(), 0, "strict no debe pedir confirmación");
    }

    #[test]
    fn tofu_without_prompter_still_auto_learns_unknown_keys() {
        let dir = TempDir::new("tofu-no-prompt");
        let path = dir.known_hosts();
        let key = test_key(KEY_A);

        assert_eq!(
            verify_host_key(HostKeyPolicy::Tofu, "example.com", 2222, &key, Some(&path), None),
            HostKeyOutcome::Accepted
        );
        assert!(check_known_hosts_path("example.com", 2222, &key, &path).expect("check"));
    }

    #[test]
    fn replace_known_host_key_removes_duplicates_and_preserves_other_hosts() {
        let dir = TempDir::new("replace-known-hosts");
        let path = dir.known_hosts();
        let old = test_key(KEY_A);
        let new = test_key(KEY_B);
        let other = test_key(KEY_B);

        learn_known_hosts_path("example.com", 2222, &old, &path).expect("learn old");
        learn_known_hosts_path("example.com", 2222, &old, &path).expect("duplicate old");
        learn_known_hosts_path("other.example.com", 22, &other, &path).expect("learn other");
        let mut content = std::fs::read_to_string(&path).expect("read known_hosts");
        content.push_str("# comentario conservado\n");
        std::fs::write(&path, content).expect("write comment");

        replace_known_host_key("example.com", 2222, &new, &path).expect("replace key");

        let recorded =
            known_host_keys_path("example.com", 2222, &path).expect("recorded example.com");
        assert_eq!(recorded.len(), 1, "el host cambiado debe quedar en una sola línea");
        assert_eq!(recorded[0].1, new);
        assert!(
            check_known_hosts_path("other.example.com", 22, &other, &path).expect("check other"),
            "las claves de otros hosts no deben borrarse"
        );
        let content = std::fs::read_to_string(&path).expect("read known_hosts");
        assert!(content.contains("# comentario conservado"), "los comentarios se conservan");
    }

    #[test]
    fn forward_routes_register_lookup_and_unregister() {
        let routes = ForwardRoutes::default();
        let key = ForwardRouteKey::new("example.com", 22, "127.0.0.1", 8080);
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel::<ForwardedChannel>();

        assert!(routes.register(key.clone(), sender), "la primera ruta debe registrarse");
        assert!(routes.sender_for(&key).is_some(), "la ruta registrada debe resolverse");

        let other = ForwardRouteKey::new("example.com", 22, "127.0.0.1", 8081);
        assert!(routes.sender_for(&other).is_none(), "otra dirección no debe coincidir");

        assert!(routes.unregister(&key).is_some(), "la ruta debe poder retirarse");
        assert!(routes.sender_for(&key).is_none(), "una ruta retirada ya no resuelve");
    }

    #[test]
    fn forward_routes_reject_a_duplicate_endpoint() {
        let routes = ForwardRoutes::default();
        let key = ForwardRouteKey::new("example.com", 22, "127.0.0.1", 8080);
        let (first, _first_receiver) = tokio::sync::mpsc::unbounded_channel::<ForwardedChannel>();
        let (second, _second_receiver) = tokio::sync::mpsc::unbounded_channel::<ForwardedChannel>();

        assert!(routes.register(key.clone(), first));
        assert!(!routes.register(key, second), "dos reglas no pueden compartir el mismo puerto remoto");
    }
}

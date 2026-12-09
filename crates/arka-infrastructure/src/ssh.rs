use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{bail, Context, Result};
use arka_application::RemoteAuth;
use russh::keys::{
    agent::client::{AgentClient, AgentStream},
    known_hosts::{check_known_hosts_path, learn_known_hosts_path},
    HashAlg, PublicKey, PublicKeyOrCertificate,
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
fn verify_host_key(
    policy: HostKeyPolicy,
    host: &str,
    port: u16,
    key: &PublicKey,
    known_hosts: Option<&Path>,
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

    match check_known_hosts_path(host, port, key, path) {
        Ok(true) => HostKeyOutcome::Accepted,
        Ok(false) if policy == HostKeyPolicy::Strict => HostKeyOutcome::Rejected(format!(
            "host key desconocida para {host}:{port} (política strict, huella {fingerprint}): no está en {}",
            path.display()
        )),
        Ok(false) => match learn_known_hosts_path(host, port, key, path) {
            Ok(()) => HostKeyOutcome::Accepted,
            Err(error) => HostKeyOutcome::Rejected(format!(
                "no se pudo guardar la host key de {host}:{port} (huella {fingerprint}) en {}: {error}",
                path.display()
            )),
        },
        Err(error) => HostKeyOutcome::Rejected(format!(
            "la host key de {host}:{port} (huella {fingerprint}) no coincide con {}: {error}",
            path.display()
        )),
    }
}

/// Minimal russh client handler that enforces the host key policy and records
/// a user-readable rejection reason for `connect`.
pub(crate) struct ClientHandler {
    host: String,
    port: u16,
    policy: HostKeyPolicy,
    rejection: Arc<Mutex<Option<String>>>,
}

impl ClientHandler {
    fn new(
        host: impl Into<String>,
        port: u16,
        policy: HostKeyPolicy,
        rejection: Arc<Mutex<Option<String>>>,
    ) -> Self {
        Self { host: host.into(), port, policy, rejection }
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

        match verify_host_key(
            self.policy,
            &self.host,
            self.port,
            &public_key,
            known_hosts.as_deref(),
        ) {
            HostKeyOutcome::Accepted | HostKeyOutcome::AcceptedInsecure => Ok(true),
            HostKeyOutcome::Rejected(reason) => {
                self.reject(reason);
                Ok(false)
            }
        }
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

/// Connects and authenticates. Shared by the interactive shell and the metrics
/// probe, so both use exactly the same auth path.
pub(crate) async fn connect(
    hostname: &str,
    port: u16,
    username: &str,
    auth: &RemoteAuth,
) -> Result<ClientSession> {
    let config = Arc::new(russh::client::Config {
        inactivity_timeout: Some(Duration::from_secs(90)),
        ..Default::default()
    });

    let rejection = Arc::new(Mutex::new(None));
    let handler =
        ClientHandler::new(hostname, port, HostKeyPolicy::from_env(), Arc::clone(&rejection));

    let mut session = match russh::client::connect(config, (hostname, port), handler).await {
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

    let auth_result = match auth {
        RemoteAuth::Password(password) => session.authenticate_password(username, password).await?,
        RemoteAuth::PrivateKey { path } => {
            let path = expand_tilde(path);
            let key_pair = russh::keys::load_secret_key(&path, None)
                .with_context(|| format!("no se pudo leer la clave {}", path.display()))?;
            let hash = session.best_supported_rsa_hash().await?.flatten();
            let key = russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key_pair), hash);
            session.authenticate_publickey(username, key).await?
        }
        RemoteAuth::Agent => {
            authenticate_with_agent(&mut session, hostname, username).await?;
            return Ok(session);
        }
    };

    if !auth_result.success() {
        bail!("autenticación SSH rechazada para {username}@{hostname}");
    }

    Ok(session)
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

        match verify_host_key(
            HostKeyPolicy::Strict,
            "example.com",
            2222,
            &key,
            Some(&dir.known_hosts()),
        ) {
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
            verify_host_key(HostKeyPolicy::Strict, "example.com", 2222, &key, Some(&path)),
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

        match verify_host_key(HostKeyPolicy::Strict, "example.com", 2222, &offered, Some(&path)) {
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
            verify_host_key(HostKeyPolicy::Tofu, "example.com", 2222, &key_a, Some(&path)),
            HostKeyOutcome::Accepted
        );
        assert!(
            check_known_hosts_path("example.com", 2222, &key_a, &path).expect("check known hosts")
        );

        // A subsequent connection with the same key is accepted.
        assert_eq!(
            verify_host_key(HostKeyPolicy::Tofu, "example.com", 2222, &key_a, Some(&path)),
            HostKeyOutcome::Accepted
        );

        // A different key for the same host is a changed key: reject with the
        // fingerprint so the user can compare it out of band.
        match verify_host_key(HostKeyPolicy::Tofu, "example.com", 2222, &key_b, Some(&path)) {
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

        match verify_host_key(HostKeyPolicy::Tofu, "example.com", 2222, &key, Some(&path)) {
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
            verify_host_key(HostKeyPolicy::Insecure, "example.com", 2222, &test_key(KEY_A), None),
            HostKeyOutcome::AcceptedInsecure
        );
    }

    #[test]
    fn missing_known_hosts_location_rejects_when_not_insecure() {
        assert!(matches!(
            verify_host_key(HostKeyPolicy::Strict, "example.com", 2222, &test_key(KEY_A), None),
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
}

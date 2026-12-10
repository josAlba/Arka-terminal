use std::{
    fmt,
    path::{Path, PathBuf},
    sync::mpsc::Receiver,
};

use arka_domain::{
    AuthMethod, Host, HostId, Profile, ProfileId, ServerMetrics, Session, SessionId, Snippet,
    SnippetId, WorkspaceContext,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroizing;

/// Persistence failure. Adapters map their native errors into this type.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("error de persistencia: {0}")]
pub struct RepositoryError(pub String);

impl RepositoryError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Failure while reading or writing a secret.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("error del almacén de secretos: {0}")]
pub struct SecretError(pub String);

impl SecretError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("error de terminal: {0}")]
pub struct TerminalError(pub String);

impl TerminalError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    #[must_use]
    pub fn not_found(session: SessionId) -> Self {
        Self(format!("no existe la sesión {session}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("error de métricas: {0}")]
pub struct ProbeError(pub String);

impl ProbeError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("error al inspeccionar el workspace: {0}")]
pub struct WorkspaceError(pub String);

impl WorkspaceError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Failure while reading an OpenSSH client configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("error al leer la configuración SSH: {0}")]
pub struct SshConfigError(pub String);

impl SshConfigError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// A host discovered in `~/.ssh/config`, before domain validation.
///
/// The importer never resolves secrets: it only maps `User`, `Port`,
/// `HostName` and `IdentityFile` into an auth *method*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedHost {
    pub name: String,
    pub hostname: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthMethod,
}

/// One host key recorded in the local `known_hosts` file.
///
/// Both fields are public information: an algorithm name and a SHA-256
/// fingerprint. They never carry private key material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownHostKeyView {
    pub algorithm: String,
    pub fingerprint: String,
}

/// Failure while reading the local `known_hosts` file.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("error al leer las claves conocidas: {0}")]
pub struct KnownHostsError(pub String);

impl KnownHostsError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Version of the portable vault document understood by this build.
pub const VAULT_VERSION: u32 = 1;

/// Portable, secret-free snapshot of the local vault.
///
/// The document carries hosts, snippets and the profile in plain JSON. It never
/// contains passwords, passphrases or key material; `AuthMethod::Password`
/// only records that the user authenticates with a password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultDocument {
    pub version: u32,
    pub exported_at: String,
    pub hosts: Vec<VaultHost>,
    pub snippets: Vec<VaultSnippet>,
    pub profile: Option<VaultProfile>,
}

/// One host inside a [`VaultDocument`]. Deliberately has no password field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultHost {
    pub name: String,
    pub hostname: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthMethod,
    pub tags: Vec<String>,
    pub group: Option<String>,
    pub favorite: bool,
}

/// One reusable snippet inside a [`VaultDocument`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSnippet {
    pub name: String,
    pub command: String,
    pub tags: Vec<String>,
}

/// Optional profile inside a [`VaultDocument`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultProfile {
    pub name: String,
    pub email: Option<String>,
    pub accent: Option<String>,
}

/// Failure while reading or writing a vault document.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("error del vault: {0}")]
pub struct VaultError(pub String);

impl VaultError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Persistence port for the portable vault document.
///
/// `location` reports where the document lives so the UI can tell the user
/// which file was written. Adapters must never serialize secrets.
pub trait VaultStore: Send + Sync {
    fn write(&self, document: &VaultDocument) -> Result<(), VaultError>;
    fn read(&self) -> Result<VaultDocument, VaultError>;
    fn location(&self) -> String;
}

/// Time source, injected to keep handlers deterministic in tests.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

/// Identity generator, injected so tests can be deterministic.
pub trait IdGenerator: Send + Sync {
    fn host_id(&self) -> HostId;
    fn session_id(&self) -> SessionId;
    fn profile_id(&self) -> ProfileId;

    /// Snippets are identified by UUIDs too. The default keeps adapters that
    /// do not need deterministic snippet ids unchanged.
    fn snippet_id(&self) -> SnippetId {
        SnippetId::new()
    }
}

/// Persistence port for the host aggregate.
pub trait HostRepository: Send + Sync {
    fn save(&self, host: &Host) -> Result<(), RepositoryError>;
    fn find_by_id(&self, id: HostId) -> Result<Option<Host>, RepositoryError>;
    fn list(&self) -> Result<Vec<Host>, RepositoryError>;
    fn delete(&self, id: HostId) -> Result<(), RepositoryError>;
}

/// Persistence port for the local profiles (ARK-405).
///
/// `save` upserts one profile by its id, so several profiles can coexist.
/// `find` returns the profile currently selected as active (falling back to the
/// first one) while `list` returns every saved profile.
pub trait ProfileRepository: Send + Sync {
    fn save(&self, profile: &Profile) -> Result<(), RepositoryError>;
    fn find(&self) -> Result<Option<Profile>, RepositoryError>;
    fn list(&self) -> Result<Vec<Profile>, RepositoryError>;
    fn delete(&self, id: ProfileId) -> Result<(), RepositoryError>;
    /// Marks which profile `find` should return. `None` clears the selection.
    fn set_active(&self, id: Option<ProfileId>) -> Result<(), RepositoryError>;
}

/// Persistence port for live terminal sessions.
pub trait SessionRepository: Send + Sync {
    fn save(&self, session: &Session) -> Result<(), RepositoryError>;
    fn find(&self, id: SessionId) -> Result<Option<Session>, RepositoryError>;
    fn list(&self) -> Result<Vec<Session>, RepositoryError>;
    fn remove(&self, id: SessionId) -> Result<(), RepositoryError>;
}

/// Persistence port for reusable command snippets.
pub trait SnippetRepository: Send + Sync {
    fn save(&self, snippet: &Snippet) -> Result<(), RepositoryError>;
    fn find_by_id(&self, id: SnippetId) -> Result<Option<Snippet>, RepositoryError>;
    fn list(&self) -> Result<Vec<Snippet>, RepositoryError>;
    fn delete(&self, id: SnippetId) -> Result<(), RepositoryError>;
}

/// Secret storage port (passwords, passphrases).
pub trait SecretStore: Send + Sync {
    fn set_password(&self, host: HostId, password: &str) -> Result<(), SecretError>;
    fn get_password(&self, host: HostId) -> Result<Option<String>, SecretError>;
    fn delete_password(&self, host: HostId) -> Result<(), SecretError>;
}

/// Authentication material resolved for a remote session.
///
/// Password material lives in a [`Zeroizing`] buffer so it is wiped when the
/// value is dropped, and `Debug` never prints it (ARK-003).
#[derive(Clone, PartialEq, Eq)]
pub enum RemoteAuth {
    Password(Zeroizing<String>),
    PrivateKey { path: PathBuf },
    Agent,
}

impl fmt::Debug for RemoteAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password(_) => f.write_str("Password(***)"),
            Self::PrivateKey { path } => f.debug_tuple("PrivateKey").field(path).finish(),
            Self::Agent => f.write_str("Agent"),
        }
    }
}

impl RemoteAuth {
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Password(_) => "password",
            Self::PrivateKey { .. } => "private_key",
            Self::Agent => "agent",
        }
    }
}

/// Everything a terminal backend needs to start a shell.
// Local and remote variants intentionally carry connection data inline; this is
// constructed once per session, not in a hot path.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalSpec {
    Local {
        shell: String,
        cwd: Option<PathBuf>,
        cols: u16,
        rows: u16,
    },
    Remote {
        host_id: HostId,
        hostname: String,
        port: u16,
        username: String,
        auth: RemoteAuth,
        cols: u16,
        rows: u16,
    },
}

/// Events streamed from a terminal backend to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    Connected,
    /// The transport behind the session died and the manager is retrying it.
    /// The tab stays open and keeps its state until `Connected` or `Error`.
    Reconnecting {
        attempt: u32,
        retry_in_ms: u64,
    },
    Data(Vec<u8>),
    Disconnected {
        reason: Option<String>,
    },
    Error(String),
}

/// Port implemented by the local PTY and the SSH adapters.
pub trait TerminalBackend: Send + Sync {
    fn open(
        &self,
        session_id: SessionId,
        spec: TerminalSpec,
    ) -> Result<Receiver<TerminalEvent>, TerminalError>;
    fn write(&self, session_id: SessionId, data: &[u8]) -> Result<(), TerminalError>;
    fn resize(&self, session_id: SessionId, cols: u16, rows: u16) -> Result<(), TerminalError>;
    fn close(&self, session_id: SessionId) -> Result<(), TerminalError>;
}

/// What to probe.
#[derive(Debug, Clone)]
pub enum MetricsTarget {
    Local,
    Remote { host: Box<Host>, password: Option<String> },
}

/// Port implemented by local (`sysinfo`) and remote (`/proc` over SSH) probes.
pub trait MetricsProbe: Send + Sync {
    fn probe(&self, target: &MetricsTarget) -> Result<ServerMetrics, ProbeError>;
}

/// Git / workspace detection port.
pub trait WorkspaceInspector: Send + Sync {
    fn inspect(&self, path: &Path) -> Result<WorkspaceContext, WorkspaceError>;
}

/// Git / workspace detection port for a remote host.
///
/// The adapter resolves the SSH transport through the shared connection manager
/// (ADR 0007); the host carries no secret material.
pub trait RemoteWorkspaceInspector: Send + Sync {
    fn inspect(&self, host: &Host, path: &str) -> Result<WorkspaceContext, WorkspaceError>;
}

/// One path reported by `git status`.
///
/// A file can appear twice (staged and unstaged changes): `staged` tells which
/// side of the index the entry describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitFileChange {
    pub path: String,
    pub status: String,
    pub staged: bool,
}

/// One local branch of a repository.
///
/// `current` marks the branch HEAD points at, so the UI can show it without a
/// second round trip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitBranch {
    pub name: String,
    pub current: bool,
}

/// One worktree linked to a repository (ARK-606).
///
/// `branch` is `None` for a detached worktree and `head` is the commit it
/// points at. `is_main` marks the original worktree of the repository, the one
/// the UI opens by default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitWorktree {
    pub path: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub is_main: bool,
}

/// One submodule declared by a repository (ARK-607).
///
/// `commit` is the object id recorded in the index and `initialized` is false
/// while the submodule has not been cloned yet (`-` in `git submodule status`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitSubmodule {
    pub path: String,
    pub url: String,
    pub commit: String,
    pub initialized: bool,
}

/// Failure while running a local git operation.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("error de git: {0}")]
pub struct GitOpsError(pub String);

impl GitOpsError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Local git operations on a working copy (ARK-602).
///
/// `root` is the repository root reported by [`WorkspaceInspector`]. The
/// adapter runs the `git` CLI with separate arguments, never through a shell,
/// so a path or message with spaces or metacharacters stays literal.
pub trait GitOperations: Send + Sync {
    fn status(&self, root: &str) -> Result<Vec<GitFileChange>, GitOpsError>;
    fn diff(&self, root: &str, file: &str, staged: bool) -> Result<String, GitOpsError>;
    fn stage(&self, root: &str, file: &str) -> Result<(), GitOpsError>;
    fn unstage(&self, root: &str, file: &str) -> Result<(), GitOpsError>;
    fn commit(&self, root: &str, message: &str) -> Result<String, GitOpsError>;

    /// Lists the local branches of the repository. The current branch is
    /// flagged so the UI can preselect it.
    fn branches(&self, root: &str) -> Result<Vec<GitBranch>, GitOpsError>;

    /// Switches to `branch`. When `create` is true the branch is created first
    /// (`git switch -c`), otherwise it must already exist.
    fn checkout(&self, root: &str, branch: &str, create: bool) -> Result<(), GitOpsError>;

    /// Lists every worktree linked to the repository (ARK-606). The main
    /// worktree is reported first with `is_main` set.
    fn worktrees(&self, root: &str) -> Result<Vec<GitWorktree>, GitOpsError>;

    /// Adds a worktree at `path`. When `create_branch` is set `branch` is
    /// created in the new worktree (`git worktree add -b <branch> <path>`);
    /// otherwise an existing `branch` is checked out there.
    fn add_worktree(
        &self,
        root: &str,
        path: &str,
        branch: Option<&str>,
        create_branch: bool,
    ) -> Result<(), GitOpsError>;

    /// Removes the worktree at `path`. `force` discards its uncommitted
    /// changes (`git worktree remove --force <path>`).
    fn remove_worktree(&self, root: &str, path: &str, force: bool) -> Result<(), GitOpsError>;

    /// Lists the submodules of the repository and whether they are initialized
    /// (ARK-607).
    fn submodules(&self, root: &str) -> Result<Vec<GitSubmodule>, GitOpsError>;

    /// Initializes (when `init`) and checks out the recorded submodule commits.
    fn update_submodules(&self, root: &str, init: bool, recursive: bool)
        -> Result<(), GitOpsError>;
}

/// Reads candidate hosts from an OpenSSH client configuration.
///
/// `path` is an explicit file (used by tests and future "import other file"
/// flows); `None` means the default `~/.ssh/config`.
pub trait SshConfigImporter: Send + Sync {
    fn load(&self, path: Option<&Path>) -> Result<Vec<ImportedHost>, SshConfigError>;
}

/// Reads the host keys recorded for a host in the local `known_hosts` file.
///
/// This is a read-only, local lookup: it never opens a network connection and
/// never learns new keys. A missing or empty file yields an empty list.
pub trait KnownHostsInspector: Send + Sync {
    fn inspect(&self, host: &Host) -> Result<Vec<KnownHostKeyView>, KnownHostsError>;
}

/// One remote entry returned by an SFTP directory listing.
///
/// `modified` is Unix time in seconds (SFTP reports seconds since the epoch), so
/// the port stays free of `chrono` and the UI converts it to local time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<i64>,
}

/// Failure while transferring a file over SFTP.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("error de transferencia de archivos: {0}")]
pub struct FileTransferError(pub String);

impl FileTransferError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Default number of bytes a single SFTP read returns (4 MiB).
pub const DEFAULT_FILE_READ_LIMIT: u64 = 4 * 1024 * 1024;

/// Hard ceiling for a single SFTP read (16 MiB).
///
/// Prevents an accidental "read this huge file" from allocating unbounded memory
/// on the UI thread.
pub const MAX_FILE_READ_LIMIT: u64 = 16 * 1024 * 1024;

/// Clamps a requested read limit to [`MAX_FILE_READ_LIMIT`].
#[must_use]
pub fn clamp_read_limit(requested: u64) -> u64 {
    requested.min(MAX_FILE_READ_LIMIT)
}

/// Validates a remote path before it reaches the SFTP adapter.
///
/// Empty paths and embedded NUL bytes are rejected. Path traversal (`..`) is
/// left to the server: the client never normalizes or concatenates untrusted
/// names, so it cannot silently escape the directory the user asked for.
///
/// # Errors
///
/// Returns a Spanish [`FileTransferError`] for an empty path or a NUL byte.
pub fn validate_remote_path(path: &str) -> Result<(), FileTransferError> {
    if path.is_empty() {
        return Err(FileTransferError::new("la ruta remota no puede estar vacía"));
    }
    if path.contains('\0') {
        return Err(FileTransferError::new("la ruta remota no puede contener bytes nulos"));
    }
    Ok(())
}

/// Remote file operations over a host's shared SSH transport (ARK-111).
///
/// The adapter resolves auth through the same connection manager as the
/// terminal and metrics, so listing a directory never opens a second handshake.
/// Implementations must validate paths with [`validate_remote_path`] and never
/// read more than the requested `max_bytes`.
pub trait FileTransfer: Send + Sync {
    fn list(&self, host: &Host, path: &str) -> Result<Vec<RemoteEntry>, FileTransferError>;

    /// Reads at most `max_bytes` from `path`.
    ///
    /// Implementations clamp the value with [`clamp_read_limit`] and fail
    /// instead of returning a truncated file.
    fn read(&self, host: &Host, path: &str, max_bytes: u64) -> Result<Vec<u8>, FileTransferError>;

    fn write(&self, host: &Host, path: &str, data: &[u8]) -> Result<(), FileTransferError>;

    fn mkdir(&self, host: &Host, path: &str) -> Result<(), FileTransferError>;

    fn rename(&self, host: &Host, from: &str, to: &str) -> Result<(), FileTransferError>;

    fn delete(&self, host: &Host, path: &str, is_dir: bool) -> Result<(), FileTransferError>;
}

// ---------------------------------------------------------------------------
// TCP port forwarding (ARK-110)
// ---------------------------------------------------------------------------

/// Direction and endpoints of one TCP forwarding rule.
///
/// `Local` listens on this machine and tunnels every accepted connection to
/// `target_host:target_port` through the SSH server (`ssh -L`). `Remote` asks
/// the SSH server to listen and connect back to the local target (`ssh -R`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardRule {
    Local { bind: String, bind_port: u16, target_host: String, target_port: u16 },
    Remote { bind: String, bind_port: u16, target_host: String, target_port: u16 },
}

impl ForwardRule {
    /// Address the listener binds (locally for `Local`, on the server for `Remote`).
    #[must_use]
    pub fn bind(&self) -> &str {
        match self {
            Self::Local { bind, .. } | Self::Remote { bind, .. } => bind,
        }
    }

    /// Port the listener binds.
    #[must_use]
    pub const fn bind_port(&self) -> u16 {
        match self {
            Self::Local { bind_port, .. } | Self::Remote { bind_port, .. } => *bind_port,
        }
    }

    /// Host the tunneled connection is sent to.
    #[must_use]
    pub fn target_host(&self) -> &str {
        match self {
            Self::Local { target_host, .. } | Self::Remote { target_host, .. } => target_host,
        }
    }

    /// Port the tunneled connection is sent to.
    #[must_use]
    pub const fn target_port(&self) -> u16 {
        match self {
            Self::Local { target_port, .. } | Self::Remote { target_port, .. } => *target_port,
        }
    }
}

/// Stable identifier for one live forward.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ForwardId(u64);

impl ForwardId {
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

impl fmt::Display for ForwardId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Opaque handle returned by [`PortForwarder::start`].
///
/// The handle only carries the identity: the rule and host are reported by
/// [`PortForwarder::list`], so a stopped forward can never be resumed by
/// guessing a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ForwardHandle {
    pub id: ForwardId,
}

impl ForwardHandle {
    #[must_use]
    pub const fn new(id: ForwardId) -> Self {
        Self { id }
    }
}

/// One forward currently owned by the adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveForward {
    pub handle: ForwardHandle,
    pub host_id: HostId,
    pub rule: ForwardRule,
}

/// Failure while starting, stopping or listing a forward.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ForwardError {
    #[error("regla de reenvío inválida: {0}")]
    InvalidRule(String),
    #[error("reenvío no soportado: {0}")]
    Unsupported(String),
    #[error("no existe el reenvío {0}")]
    NotFound(ForwardId),
    #[error("error de reenvío: {0}")]
    Backend(String),
}

/// Whether `bind` stays on this machine.
fn is_loopback_bind(bind: &str) -> bool {
    let bind = bind.trim();
    bind == "localhost"
        || bind.parse::<std::net::IpAddr>().is_ok_and(|address| address.is_loopback())
}

/// Validates a forwarding rule before it reaches the adapter.
///
/// Ports must be non-zero, both hosts must be non-empty and free of NUL bytes,
/// and a local rule may only bind a loopback address: exposing a tunnel to the
/// network has to be a deliberate future opt-in, not the default.
///
/// # Errors
///
/// Returns [`ForwardError::InvalidRule`] with a Spanish reason.
pub fn validate_forward_rule(rule: &ForwardRule) -> Result<(), ForwardError> {
    let bind = rule.bind().trim();
    let target = rule.target_host().trim();

    if bind.is_empty() {
        return Err(ForwardError::InvalidRule(
            "la dirección de escucha no puede estar vacía".to_owned(),
        ));
    }
    if target.is_empty() {
        return Err(ForwardError::InvalidRule(
            "el host de destino no puede estar vacío".to_owned(),
        ));
    }
    if rule.bind().contains('\0') || rule.target_host().contains('\0') {
        return Err(ForwardError::InvalidRule(
            "la regla de reenvío no puede contener bytes nulos".to_owned(),
        ));
    }
    if rule.bind_port() == 0 {
        return Err(ForwardError::InvalidRule(
            "el puerto de escucha debe ser distinto de 0".to_owned(),
        ));
    }
    if rule.target_port() == 0 {
        return Err(ForwardError::InvalidRule(
            "el puerto de destino debe ser distinto de 0".to_owned(),
        ));
    }
    if matches!(rule, ForwardRule::Local { .. }) && !is_loopback_bind(bind) {
        return Err(ForwardError::InvalidRule(format!(
            "la escucha local debe usar una dirección loopback (127.0.0.1, ::1 o localhost): {bind}"
        )));
    }
    Ok(())
}

/// Manages TCP port forwards over a host's shared SSH transport.
///
/// Adapters validate the rule, keep at most one bounded worker per forward and
/// stop forwarding as soon as [`PortForwarder::stop`] returns. Remote
/// forwarding may report [`ForwardError::Unsupported`] while the transport
/// does not expose the server-initiated channels.
pub trait PortForwarder: Send + Sync {
    fn start(&self, host: &Host, rule: ForwardRule) -> Result<ForwardHandle, ForwardError>;
    fn stop(&self, handle: ForwardHandle) -> Result<(), ForwardError>;
    fn list(&self) -> Vec<ActiveForward>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SshAuthKind, SshConnectionKey};
    use zeroize::Zeroizing;

    #[test]
    fn remote_auth_debug_redacts_the_password() {
        let password = "hunter2-super-secreto";
        let auth = RemoteAuth::Password(Zeroizing::new(password.to_string()));

        let debug = format!("{auth:?}");

        assert!(!debug.contains(password), "Debug no debe filtrar la contraseña: {debug}");
        assert!(debug.contains("***"), "Debug debe indicar que oculta el secreto: {debug}");
        assert_eq!(debug, "Password(***)");
        assert_eq!(auth.kind(), "password");
    }

    #[test]
    fn remote_auth_password_payload_is_zeroizing() {
        let secret = "secreto-de-prueba";
        let auth = RemoteAuth::Password(Zeroizing::new(secret.to_string()));

        match &auth {
            RemoteAuth::Password(password) => {
                // Type-level guarantee: the payload is `Zeroizing<String>`, whose
                // `Drop` zeroizes the heap buffer (see the probe test below).
                let password: &Zeroizing<String> = password;
                assert_eq!(password.as_str(), secret);
                assert_eq!(password.len(), secret.len());
            }
            other => panic!("se esperaba la variante Password, llegó {other:?}"),
        }
    }

    /// `Zeroizing` wipes its payload on drop. Zeroed memory is not readable from
    /// safe code, so a probe payload records the `zeroize()` call instead.
    #[test]
    fn zeroizing_calls_zeroize_when_dropped() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };

        struct Probe(Arc<AtomicBool>);

        impl zeroize::Zeroize for Probe {
            fn zeroize(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let zeroized = Arc::new(AtomicBool::new(false));
        let payload = Zeroizing::new(Probe(Arc::clone(&zeroized)));

        assert!(!zeroized.load(Ordering::SeqCst), "no debe zeroizar antes de dropear");
        drop(payload);
        assert!(zeroized.load(Ordering::SeqCst), "Zeroizing debe zeroizar al dropear");
    }

    #[test]
    fn terminal_spec_debug_redacts_the_password() {
        let secret = "hunter2-super-secreto";
        let spec = TerminalSpec::Remote {
            host_id: HostId::new(),
            hostname: "srv.example.com".to_string(),
            port: 2222,
            username: "deploy".to_string(),
            auth: RemoteAuth::Password(Zeroizing::new(secret.to_string())),
            cols: 80,
            rows: 24,
        };

        let debug = format!("{spec:?}");

        assert!(!debug.contains(secret), "TerminalSpec no debe filtrar la contraseña: {debug}");
    }

    #[test]
    fn remote_auth_debug_keeps_non_secret_variants_readable() {
        assert_eq!(format!("{:?}", RemoteAuth::Agent), "Agent");

        let debug = format!("{:?}", RemoteAuth::PrivateKey { path: PathBuf::from("~/.ssh/id") });
        assert!(debug.contains("PrivateKey"));
        assert!(debug.contains("id"), "la ruta es útil para diagnosticar: {debug}");
    }

    #[test]
    fn ssh_connection_key_debug_contains_no_secret_material() {
        let key = SshConnectionKey {
            host_id: HostId::new(),
            hostname: "srv.example.com".to_string(),
            port: 2222,
            username: "deploy".to_string(),
            auth_kind: SshAuthKind::Password,
        };

        let debug = format!("{key:?}");

        assert!(debug.contains("srv.example.com"), "Debug inesperado: {debug}");
        assert!(debug.contains("deploy"), "Debug inesperado: {debug}");
        assert!(debug.contains("Password"), "Debug inesperado: {debug}");
        assert!(!debug.contains("secret"), "la clave no debe llevar secretos: {debug}");
        assert!(!debug.contains("path"), "la clave no debe llevar rutas de clave: {debug}");
        assert!(!debug.contains("PrivateKey"), "la clave solo guarda el tipo de auth: {debug}");
    }

    #[test]
    fn rejects_empty_remote_paths() {
        let error = validate_remote_path("").expect_err("una ruta vacía no es válida");
        assert!(error.0.contains("vacía"), "mensaje inesperado: {}", error.0);
    }

    #[test]
    fn rejects_remote_paths_with_nul_bytes() {
        let error = validate_remote_path("/srv/a\0b").expect_err("NUL no es válido");
        assert!(error.0.contains("nulos"), "mensaje inesperado: {}", error.0);
    }

    #[test]
    fn accepts_absolute_relative_and_traversal_paths() {
        assert!(validate_remote_path("/srv/app").is_ok());
        assert!(validate_remote_path("relative/dir").is_ok());
        // The server decides what `..` means; the client only rejects NUL/empty.
        assert!(validate_remote_path("../up").is_ok());
    }

    #[test]
    fn clamps_read_limits_to_the_hard_ceiling() {
        assert_eq!(clamp_read_limit(0), 0);
        assert_eq!(clamp_read_limit(1_024), 1_024);
        assert_eq!(clamp_read_limit(MAX_FILE_READ_LIMIT), MAX_FILE_READ_LIMIT);
        assert_eq!(clamp_read_limit(MAX_FILE_READ_LIMIT + 1), MAX_FILE_READ_LIMIT);
        assert_eq!(clamp_read_limit(u64::MAX), MAX_FILE_READ_LIMIT);
    }

    #[test]
    #[allow(clippy::assertions_on_constants)]
    fn default_limit_is_four_mebibytes() {
        assert_eq!(DEFAULT_FILE_READ_LIMIT, 4 * 1024 * 1024);
        assert_eq!(MAX_FILE_READ_LIMIT, 16 * 1024 * 1024);
    }

    fn local(bind: &str, bind_port: u16, target_host: &str, target_port: u16) -> ForwardRule {
        ForwardRule::Local {
            bind: bind.to_owned(),
            bind_port,
            target_host: target_host.to_owned(),
            target_port,
        }
    }

    fn remote(bind: &str, bind_port: u16, target_host: &str, target_port: u16) -> ForwardRule {
        ForwardRule::Remote {
            bind: bind.to_owned(),
            bind_port,
            target_host: target_host.to_owned(),
            target_port,
        }
    }

    #[test]
    fn accepts_a_loopback_local_rule() {
        for bind in ["127.0.0.1", "localhost", "::1"] {
            assert!(
                validate_forward_rule(&local(bind, 8080, "db.internal", 5432)).is_ok(),
                "{bind} debería ser una escucha loopback válida"
            );
        }
    }

    #[test]
    fn local_forwarding_rejects_a_network_wide_bind() {
        let error = validate_forward_rule(&local("0.0.0.0", 8080, "db.internal", 5432))
            .expect_err("0.0.0.0 no es loopback");

        assert!(
            matches!(error, ForwardError::InvalidRule(ref reason) if reason.contains("loopback"))
        );
    }

    #[test]
    fn rejects_zero_ports() {
        let error = validate_forward_rule(&local("127.0.0.1", 0, "db.internal", 5432))
            .expect_err("el puerto de escucha no puede ser 0");
        assert!(
            matches!(error, ForwardError::InvalidRule(ref reason) if reason.contains("escucha"))
        );

        let error = validate_forward_rule(&local("127.0.0.1", 8080, "db.internal", 0))
            .expect_err("el puerto de destino no puede ser 0");
        assert!(
            matches!(error, ForwardError::InvalidRule(ref reason) if reason.contains("destino"))
        );
    }

    #[test]
    fn rejects_empty_hosts() {
        assert!(validate_forward_rule(&local("   ", 8080, "db.internal", 5432)).is_err());
        assert!(validate_forward_rule(&local("127.0.0.1", 8080, "  ", 5432)).is_err());
    }

    #[test]
    fn rejects_nul_bytes_in_hosts() {
        let error = validate_forward_rule(&local("127.0.0.1", 8080, "db\0internal", 5432))
            .expect_err("NUL no es válido");
        assert!(matches!(error, ForwardError::InvalidRule(ref reason) if reason.contains("nulos")));
    }

    #[test]
    fn remote_rules_skip_the_loopback_restriction() {
        // The bind address lives on the server, so a non-loopback value is
        // allowed by validation; the adapter still reports it as unsupported.
        assert!(validate_forward_rule(&remote("0.0.0.0", 8080, "127.0.0.1", 3000)).is_ok());
        assert!(validate_forward_rule(&remote("127.0.0.1", 0, "127.0.0.1", 3000)).is_err());
    }

    #[test]
    fn handle_identity_is_the_forward_id() {
        let first = ForwardHandle::new(ForwardId::new(7));
        let same = ForwardHandle::new(ForwardId::new(7));
        let other = ForwardHandle::new(ForwardId::new(8));

        assert_eq!(first, same);
        assert_ne!(first, other);
        assert_eq!(first.id.value(), 7);
        assert_eq!(first.id.to_string(), "7");
    }
}

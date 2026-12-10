use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{mpsc::Receiver, Arc, Mutex, OnceLock},
    time::Instant,
};

use arka_application::{
    Application, Dependencies, FileTransfer, GitOperations, KnownHostsInspector, MetricsProbe,
    PortForwarder, ProbeError, RemoteWorkspaceInspector, RepositoryError, SecretError,
    SshConfigImporter, SshConnectionManager, TerminalBackend, TerminalError, TerminalEvent,
    TerminalSpec, VaultStore, WorkspaceInspector,
};
use arka_domain::SessionId;
use thiserror::Error;

use crate::{
    auth_prompt::{prompt_channel as auth_prompt_channel, AuthPromptHandle, AuthPromptRequest},
    clock::{SystemClock, UuidIds},
    config::ResolvedConfig,
    diagnostics,
    git_ops::CliGitOperations,
    host_key_prompt::{prompt_channel, HostKeyPromptRequest},
    instance_lock::{InstanceLock, InstanceLockError},
    known_hosts_info::FileKnownHostsInspector,
    local_terminal::{LocalPtyBackend, LocalTerminalOptions, ShellIntegration},
    metrics::SystemMetricsProbe,
    paths::ensure_data_dir_at,
    port_forward::RusshPortForwarder,
    remote_git::SshRemoteGitInspector,
    secrets::fallback_store,
    sftp::RusshSftpTransfer,
    sqlite::SqliteStore,
    ssh_config::FileSshConfigImporter,
    ssh_manager::{RepositoryAuthResolver, RusshConnectionManager},
    ssh_terminal::SshTerminalBackend,
    vault_file::FileVaultStore,
    workspace::GitCliInspector,
};

#[derive(Debug, Error)]
pub enum BootstrapError {
    #[error(transparent)]
    Repository(#[from] RepositoryError),
    #[error(transparent)]
    Secret(#[from] SecretError),
    #[error(transparent)]
    Probe(#[from] ProbeError),
    #[error(transparent)]
    Terminal(#[from] TerminalError),
    #[error("error de E/S al preparar el directorio de datos: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    InstanceLock(#[from] InstanceLockError),
}

/// Environment variable that turns the startup trace on.
const STARTUP_TRACE_ENV: &str = "ARKA_STARTUP_TRACE";

/// Process-wide origin for opt-in startup timings.
///
/// `main` and [`bootstrap`] each hold their own [`StartupTrace`], but every
/// mark is reported against this single instant so the phases stay comparable.
fn startup_origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

/// Opt-in startup profiler driven by `ARKA_STARTUP_TRACE`.
///
/// When `ARKA_STARTUP_TRACE` is `1`/`true`/`yes`/`on`, each
/// [`StartupTrace::mark`] writes one line to stderr with the delta since the
/// previous mark and the total since the process origin. With the variable
/// unset (the default) every method is a no-op, so startup order, behavior and
/// output do not change. It is a local diagnostic only: nothing is collected
/// or sent anywhere.
#[derive(Debug)]
pub struct StartupTrace {
    enabled: bool,
    last: Instant,
}

impl StartupTrace {
    /// Builds a trace honoring `ARKA_STARTUP_TRACE`.
    #[must_use]
    pub fn from_env() -> Self {
        let enabled =
            std::env::var(STARTUP_TRACE_ENV).is_ok_and(|value| trace_enabled(Some(value.as_str())));
        let origin = if enabled { startup_origin() } else { Instant::now() };
        Self { enabled, last: origin }
    }

    /// Whether marks will be printed. Lets callers skip trace-only wrapping.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Prints a phase mark to stderr. No-op when tracing is disabled.
    pub fn mark(&mut self, phase: &str) {
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        eprintln!(
            "arka-startup: {phase:<14} +{:>7.1} ms  total {:>7.1} ms",
            now.duration_since(self.last).as_secs_f64() * 1000.0,
            now.duration_since(startup_origin()).as_secs_f64() * 1000.0,
        );
        self.last = now;
    }
}

/// Parses the accepted truthy values for [`STARTUP_TRACE_ENV`].
#[must_use]
fn trace_enabled(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|value| value.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

/// Fully wired application plus the data directory it uses.
pub struct ArkaRuntime {
    pub application: Arc<Application>,
    pub data_dir: PathBuf,
    /// Effective configuration resolved from the environment and `config.json`.
    pub config: ResolvedConfig,
    /// Non-fatal problems found during startup, in Spanish, ready to display.
    pub warnings: Vec<String>,
    /// Pending SSH host-key confirmations the UI must answer (ARK-204P).
    pub host_key_prompts: Receiver<HostKeyPromptRequest>,
    /// Pending keyboard-interactive challenges the UI must answer (ARK-225).
    pub auth_prompts: Receiver<AuthPromptRequest>,
    /// UI-side handle used to answer or cancel pending auth challenges.
    pub auth_prompt_handle: AuthPromptHandle,
    /// Keeps the single-instance advisory lock alive for the whole runtime.
    _instance_lock: InstanceLock,
}

/// Spanish warning for a corrupt database that was moved aside and replaced by
/// a fresh one. The original bytes are kept at `path`.
#[must_use]
pub fn recovery_warning(path: &Path) -> String {
    format!(
        "Se recuperó una base de datos corrupta. El archivo original se conservó en {}.",
        path.display()
    )
}

/// Spanish warning shown when the OS keyring is unreachable and passwords will
/// be written to the plaintext `secrets.json` fallback.
#[must_use]
pub fn keyring_warning() -> String {
    "El keyring del sistema no está disponible; las contraseñas se guardarán en secrets.json sin cifrar."
        .to_owned()
}

/// Startup warnings derived from the store state. Empty on a normal open.
#[must_use]
fn startup_warnings(recovered: Option<&Path>, keyring_available: Option<bool>) -> Vec<String> {
    let mut warnings: Vec<String> = recovered.map(recovery_warning).into_iter().collect();
    if keyring_available == Some(false) {
        warnings.push(keyring_warning());
    }
    warnings
}

/// Returns the key to open the database with, or fails fast when encryption is
/// enabled but no passphrase was configured.
fn database_key(enabled: bool, passphrase: Option<&str>) -> Result<Option<&str>, SecretError> {
    if !enabled {
        return Ok(None);
    }
    passphrase.map(Some).ok_or_else(|| {
        SecretError::new(format!(
            "el cifrado de la base de datos está activado (database_encryption = \"sqlcipher\") \
             pero no se encontró la passphrase: define {} o {}.",
            crate::secrets::PASSPHRASE_ENV,
            crate::secrets::PASSPHRASE_FILE_ENV
        ))
    })
}

#[derive(Debug, Clone, Copy)]
enum BackendRoute {
    Local,
    Ssh,
}

/// Routes each session to the local PTY or the SSH runtime.
struct TerminalRouter {
    local: Arc<LocalPtyBackend>,
    ssh: Arc<SshTerminalBackend>,
    routes: Mutex<HashMap<SessionId, BackendRoute>>,
}

impl TerminalRouter {
    fn new(local: Arc<LocalPtyBackend>, ssh: Arc<SshTerminalBackend>) -> Self {
        Self { local, ssh, routes: Mutex::new(HashMap::new()) }
    }

    fn route(&self, session_id: SessionId) -> Result<BackendRoute, TerminalError> {
        self.routes
            .lock()
            .map_err(|_| TerminalError::new("router de terminales bloqueado"))?
            .get(&session_id)
            .copied()
            .ok_or_else(|| TerminalError::not_found(session_id))
    }

    fn forget(&self, session_id: SessionId) {
        if let Ok(mut routes) = self.routes.lock() {
            routes.remove(&session_id);
        }
    }
}

impl TerminalBackend for TerminalRouter {
    fn open(
        &self,
        session_id: SessionId,
        spec: TerminalSpec,
    ) -> Result<Receiver<TerminalEvent>, TerminalError> {
        let route = match &spec {
            TerminalSpec::Local { .. } => BackendRoute::Local,
            TerminalSpec::Remote { .. } => BackendRoute::Ssh,
        };
        let events = match route {
            BackendRoute::Local => self.local.open(session_id, spec)?,
            BackendRoute::Ssh => self.ssh.open(session_id, spec)?,
        };
        self.routes
            .lock()
            .map_err(|_| TerminalError::new("router de terminales bloqueado"))?
            .insert(session_id, route);
        Ok(events)
    }

    fn write(&self, session_id: SessionId, data: &[u8]) -> Result<(), TerminalError> {
        match self.route(session_id)? {
            BackendRoute::Local => self.local.write(session_id, data),
            BackendRoute::Ssh => self.ssh.write(session_id, data),
        }
    }

    fn resize(&self, session_id: SessionId, cols: u16, rows: u16) -> Result<(), TerminalError> {
        match self.route(session_id)? {
            BackendRoute::Local => self.local.resize(session_id, cols, rows),
            BackendRoute::Ssh => self.ssh.resize(session_id, cols, rows),
        }
    }

    fn close(&self, session_id: SessionId) -> Result<(), TerminalError> {
        let result = match self.route(session_id)? {
            BackendRoute::Local => self.local.close(session_id),
            BackendRoute::Ssh => self.ssh.close(session_id),
        };
        self.forget(session_id);
        result
    }
}

/// Composition root: opens storage, builds adapters and the CQRS application.
pub fn bootstrap() -> Result<ArkaRuntime, BootstrapError> {
    let mut trace = StartupTrace::from_env();
    let config = crate::config::resolve();
    trace.mark("config");
    let data_dir = ensure_data_dir_at(&config.data_dir)?;
    // Refuse a second writer before opening the database.
    let instance_lock = InstanceLock::try_acquire_in(&data_dir)?;
    trace.mark("data-dir+lock");
    // Opt-in local diagnostics (ARK-807/ARK-808). With both options off this is
    // a no-op; with them on it installs the panic hook and records the launch
    // counter. Nothing is collected or sent: both features stay in the data
    // directory.
    let diagnostics_warnings =
        diagnostics::activate(&data_dir, config.crash_reports, config.telemetry);
    trace.mark("diagnostics");
    // The database and the `secrets.json` fallback share one passphrase. It is
    // resolved once here; parsing only happens when some encryption is on, so a
    // stale passphrase variable never breaks a plaintext setup.
    let passphrase = if config.database_encryption || config.secrets_encryption {
        let direct = std::env::var(crate::secrets::PASSPHRASE_ENV).ok();
        let file = std::env::var(crate::secrets::PASSPHRASE_FILE_ENV).ok().map(PathBuf::from);
        crate::secrets::resolve_passphrase(direct.as_deref(), file.as_deref())?
    } else {
        None
    };
    trace.mark("passphrase");
    let database_path = data_dir.join("arka.db");
    let database_key =
        database_key(config.database_encryption, passphrase.as_ref().map(|value| value.as_str()))?;
    let store = match database_key {
        Some(key) => Arc::new(SqliteStore::open_encrypted(&database_path, key)?),
        None => Arc::new(SqliteStore::open(&database_path)?),
    };
    trace.mark("database");
    // At-rest encryption is opt-in. When it is enabled, bootstrap fails fast
    // if no passphrase is available instead of persisting plaintext.
    let encryption = {
        let direct = std::env::var(crate::secrets::PASSPHRASE_ENV).ok();
        let file = std::env::var(crate::secrets::PASSPHRASE_FILE_ENV).ok().map(PathBuf::from);
        crate::secrets::encryption_from_sources(
            config.secrets_encryption,
            direct.as_deref(),
            file.as_deref(),
        )?
    };
    let secrets = Arc::new(fallback_store(data_dir.join("secrets.json"), encryption)?);
    trace.mark("secrets");
    // A single startup probe of the keyring decides whether to warn the user
    // that passwords will fall back to plaintext `secrets.json`. It may block
    // briefly on DBus but never fails bootstrap. When the fallback is
    // encrypted, an unreachable keyring is not a plaintext risk.
    let keyring_health = if config.secrets_encryption { None } else { secrets.keyring_available() };
    trace.mark("keyring");
    let mut warnings = startup_warnings(store.recovered_from(), keyring_health);
    warnings.extend(config.warnings.iter().cloned());
    warnings.extend(diagnostics_warnings);
    // Retention is best effort: a failure warns but never blocks startup.
    match store.apply_retention(config.history_retention_days) {
        Ok(removed) if removed > 0 => warnings.push(format!(
            "Se eliminaron {removed} sesiones cerradas con más de {} días.",
            config.history_retention_days
        )),
        Ok(_) => {}
        Err(error) => {
            warnings.push(format!("No se pudo aplicar la retención de historial: {error}"))
        }
    }
    trace.mark("retention");
    // Opt-in bash/zsh integration (ARK-604). Every generated file lives in the
    // data directory; the user's dotfiles are never modified and remote shells
    // are untouched. A failure only warns and keeps the historical behavior.
    let shell_integration = if config.shell_integration {
        match ShellIntegration::install(&data_dir) {
            Ok(integration) => Some(integration),
            Err(error) => {
                warnings.push(format!(
                    "No se pudo preparar la integración automática del shell ({error}); se abre \
                     el terminal local sin ella."
                ));
                None
            }
        }
    } else {
        None
    };
    trace.mark("shell-integration");
    // The SSH adapter reads its policy from the environment when it is built.
    // A policy coming from `config.json` is bridged here, before construction;
    // the environment always wins when it is already set.
    if std::env::var("ARKA_SSH_HOST_KEY_POLICY").is_err() {
        if let Some(policy) = &config.ssh_host_key_policy {
            std::env::set_var("ARKA_SSH_HOST_KEY_POLICY", policy);
        }
    }

    let auth_resolver = Arc::new(RepositoryAuthResolver::new(store.clone(), secrets.clone()));
    // One channel shared by every SSH transport: the UI drains it each frame.
    // With no UI (tests, headless), dropping the receiver makes TOFU auto-learn
    // because those transports are built without a prompter.
    let (host_key_prompter, host_key_prompts) = prompt_channel();
    // Interactive auth (OTP/2FA) travels on its own channel so the UI can tell
    // a host-key confirmation from a keyboard-interactive challenge (ARK-225).
    let (auth_prompter, auth_prompt_handle, auth_prompts) = auth_prompt_channel();
    // Keep the concrete manager so the SFTP adapter can borrow the same
    // transport; the trait object below is for terminal/metrics/git.
    let russh_manager = Arc::new(RusshConnectionManager::with_prompters(
        auth_resolver,
        Arc::clone(&host_key_prompter),
        auth_prompter,
    )?);
    let concrete_manager = Arc::clone(&russh_manager);
    let ssh_manager: Arc<dyn SshConnectionManager> = concrete_manager;

    let terminal: Arc<dyn TerminalBackend> = Arc::new(TerminalRouter::new(
        Arc::new(LocalPtyBackend::with_options(LocalTerminalOptions { shell_integration })),
        Arc::new(SshTerminalBackend::new(Arc::clone(&ssh_manager))),
    ));
    // Metrics reuse the same connection manager as the terminal: one transport
    // per host, an exec channel per poll (ARK-301).
    let metrics: Arc<dyn MetricsProbe> =
        Arc::new(SystemMetricsProbe::with_prompter(Arc::clone(&ssh_manager), host_key_prompter)?);
    let inspector: Arc<dyn WorkspaceInspector> = Arc::new(GitCliInspector);
    // Remote git context reuses the same transport: an exec channel per
    // inspection (ARK-601).
    let remote_inspector: Arc<dyn RemoteWorkspaceInspector> =
        Arc::new(SshRemoteGitInspector::new(Arc::clone(&ssh_manager)));
    // SFTP reuses the same transport as the terminal and metrics (ARK-111).
    let file_transfer: Arc<dyn FileTransfer> =
        Arc::new(RusshSftpTransfer::new(Arc::clone(&russh_manager)));
    // Local TCP forwarding reuses the same transport (ARK-110).
    let port_forwarder: Arc<dyn PortForwarder> =
        Arc::new(RusshPortForwarder::new(Arc::clone(&russh_manager)));
    // Reads only host/port/user/key-path from `~/.ssh/config`; no secrets.
    let ssh_config: Arc<dyn SshConfigImporter> = Arc::new(FileSshConfigImporter::new());
    // Read-only look at `~/.ssh/known_hosts`: public fingerprints for the editor.
    let known_hosts: Arc<dyn KnownHostsInspector> = Arc::new(FileKnownHostsInspector::new());
    // Portable snapshot without secrets; the UI exports and imports this file.
    let vault: Arc<dyn VaultStore> =
        Arc::new(FileVaultStore::new(data_dir.join("vault-export.json")));
    // Local status/diff/stage/commit; remote git stays read-only for now.
    let git_ops: Arc<dyn GitOperations> = Arc::new(CliGitOperations);
    trace.mark("adapters");

    let application = Application::new(Dependencies {
        hosts: store.clone(),
        profiles: store.clone(),
        sessions: store.clone(),
        snippets: store,
        secrets,
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidIds),
        terminal,
        metrics,
        inspector,
        remote_inspector,
        ssh_config,
        known_hosts,
        vault,
        git_ops,
        file_transfer,
        port_forwarder,
    });
    trace.mark("application");

    Ok(ArkaRuntime {
        application: Arc::new(application),
        data_dir,
        config,
        warnings,
        host_key_prompts,
        auth_prompts,
        auth_prompt_handle,
        _instance_lock: instance_lock,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn recovery_warning_names_the_backup_path() {
        let path = Path::new("/home/dev/.local/share/arka/arka.db.corrupt-1700000000");
        let warning = recovery_warning(path);

        assert!(warning.contains("recuper"), "el aviso debe explicar la recuperación: {warning}");
        assert!(warning.contains("corrupta"), "el aviso debe nombrar la corrupción: {warning}");
        assert!(
            warning.contains(&path.display().to_string()),
            "el aviso debe incluir la ruta del respaldo: {warning}"
        );
    }

    #[test]
    fn normal_startup_produces_no_warnings() {
        assert!(startup_warnings(None, None).is_empty());
        assert!(startup_warnings(None, Some(true)).is_empty());
    }

    #[test]
    fn recovery_startup_produces_a_single_warning() {
        let path = Path::new("/tmp/arka.db.corrupt-1700000000");
        let warnings = startup_warnings(Some(path), None);

        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("recuper"));
        assert!(warnings[0].contains(&path.display().to_string()));
    }

    #[test]
    fn unavailable_keyring_produces_a_warning() {
        let warnings = startup_warnings(None, Some(false));

        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("keyring"));
        assert!(
            warnings[0].contains("sin cifrar"),
            "debe advertir del texto plano: {}",
            warnings[0]
        );
    }

    #[test]
    fn recovery_and_keyring_warnings_are_both_reported() {
        let path = Path::new("/tmp/arka.db.corrupt-1700000000");
        let warnings = startup_warnings(Some(path), Some(false));

        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("recuper"));
        assert!(warnings[1].contains("keyring"));
    }

    #[test]
    fn database_encryption_without_passphrase_fails_with_a_clear_message() {
        let error = database_key(true, None).expect_err("sin passphrase debe fallar");
        let message = error.to_string();
        assert!(message.contains("database_encryption"), "mensaje inesperado: {message}");
        assert!(message.contains("passphrase"), "mensaje inesperado: {message}");
        assert!(message.contains("ARKA_SECRETS_PASSPHRASE"));
    }

    #[test]
    fn startup_trace_is_opt_in() {
        assert!(!trace_enabled(None), "sin variable la traza debe estar apagada");
        for off in ["", "0", "false", "no", "off", "maybe"] {
            assert!(!trace_enabled(Some(off)), "{off} no debe activar la traza");
        }
        for on in ["1", "true", "TRUE", "yes", "on", " true "] {
            assert!(trace_enabled(Some(on)), "{on} debe activar la traza");
        }
    }

    #[test]
    fn database_encryption_is_optional() {
        assert_eq!(database_key(false, None).unwrap(), None, "desactivado no necesita clave");
        assert_eq!(
            database_key(true, Some("clave")).unwrap(),
            Some("clave"),
            "activado devuelve la passphrase"
        );
    }
}

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{mpsc::Receiver, Arc, Mutex},
};

use arka_application::{
    Application, Dependencies, MetricsProbe, ProbeError, RemoteWorkspaceInspector, RepositoryError,
    SecretError, SshConfigImporter, SshConnectionManager, TerminalBackend, TerminalError,
    TerminalEvent, TerminalSpec, WorkspaceInspector,
};
use arka_domain::SessionId;
use thiserror::Error;

use crate::{
    clock::{SystemClock, UuidIds},
    local_terminal::LocalPtyBackend,
    metrics::SystemMetricsProbe,
    paths::{database_path, ensure_data_dir, secrets_path},
    remote_git::SshRemoteGitInspector,
    secrets::fallback_store,
    sqlite::SqliteStore,
    ssh_config::FileSshConfigImporter,
    ssh_manager::{RepositoryAuthResolver, RusshConnectionManager},
    ssh_terminal::SshTerminalBackend,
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
}

/// Fully wired application plus the data directory it uses.
pub struct ArkaRuntime {
    pub application: Arc<Application>,
    pub data_dir: PathBuf,
    /// Non-fatal problems found during startup, in Spanish, ready to display.
    pub warnings: Vec<String>,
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

/// Startup warnings derived from the store state. Empty on a normal open.
#[must_use]
fn startup_warnings(recovered: Option<&Path>) -> Vec<String> {
    recovered.map(recovery_warning).into_iter().collect()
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
    let data_dir = ensure_data_dir()?;
    let store = Arc::new(SqliteStore::open(&database_path())?);
    // Read the recovery marker before the store is moved into the application
    // dependencies: the backup path is the only trace left of a corrupted file.
    let warnings = startup_warnings(store.recovered_from());
    let secrets = Arc::new(fallback_store(secrets_path())?);

    let auth_resolver = Arc::new(RepositoryAuthResolver::new(store.clone(), secrets.clone()));
    let ssh_manager: Arc<dyn SshConnectionManager> =
        Arc::new(RusshConnectionManager::new(auth_resolver)?);

    let terminal: Arc<dyn TerminalBackend> = Arc::new(TerminalRouter::new(
        Arc::new(LocalPtyBackend::new()),
        Arc::new(SshTerminalBackend::new(Arc::clone(&ssh_manager))),
    ));
    // Metrics reuse the same connection manager as the terminal: one transport
    // per host, an exec channel per poll (ARK-301).
    let metrics: Arc<dyn MetricsProbe> =
        Arc::new(SystemMetricsProbe::new(Arc::clone(&ssh_manager))?);
    let inspector: Arc<dyn WorkspaceInspector> = Arc::new(GitCliInspector);
    // Remote git context reuses the same transport: an exec channel per
    // inspection (ARK-601).
    let remote_inspector: Arc<dyn RemoteWorkspaceInspector> =
        Arc::new(SshRemoteGitInspector::new(Arc::clone(&ssh_manager)));
    // Reads only host/port/user/key-path from `~/.ssh/config`; no secrets.
    let ssh_config: Arc<dyn SshConfigImporter> = Arc::new(FileSshConfigImporter::new());

    let application = Application::new(Dependencies {
        hosts: store.clone(),
        profiles: store.clone(),
        sessions: store,
        secrets,
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidIds),
        terminal,
        metrics,
        inspector,
        remote_inspector,
        ssh_config,
    });

    Ok(ArkaRuntime { application: Arc::new(application), data_dir, warnings })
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
        assert!(startup_warnings(None).is_empty());
    }

    #[test]
    fn recovery_startup_produces_a_single_warning() {
        let path = Path::new("/tmp/arka.db.corrupt-1700000000");
        let warnings = startup_warnings(Some(path));

        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("recuper"));
        assert!(warnings[0].contains(&path.display().to_string()));
    }
}

use std::{
    path::{Path, PathBuf},
    sync::{mpsc::Receiver, Arc},
};

use arka_domain::{
    AlertThresholds, AuthMethod, Host, HostId, HostUpdate, NewHost, ServerMetrics, Session,
    SessionError, SessionId, SessionTarget, Snippet, SnippetId, WorkspaceContext,
};

use crate::{
    error::ApplicationError,
    ports::{
        clamp_read_limit, validate_forward_rule, validate_remote_path, ActiveForward, Clock,
        FileTransfer, FileTransferError, ForwardError, ForwardHandle, ForwardRule, GitBranch,
        GitFileChange, GitOperations, GitOpsError, GitSubmodule, GitWorktree, HostRepository,
        IdGenerator, MetricsProbe, MetricsTarget, PortForwarder, ProfileRepository, RemoteAuth,
        RemoteEntry, RemoteWorkspaceInspector, SecretStore, SessionRepository, SnippetRepository,
        SshConfigImporter, TerminalBackend, TerminalEvent, TerminalSpec, VaultDocument, VaultError,
        VaultHost, VaultProfile, VaultSnippet, VaultStore, WorkspaceInspector,
        DEFAULT_FILE_READ_LIMIT, VAULT_VERSION,
    },
    views::HostView,
};

use super::cqrs::{Command, CommandHandler};

// ---------------------------------------------------------------------------
// Hosts
// ---------------------------------------------------------------------------

/// Saves a new SSH endpoint.
#[derive(Debug, Clone)]
pub struct CreateHost {
    pub name: String,
    pub hostname: String,
    pub port: Option<u16>,
    pub username: String,
    pub auth: AuthMethod,
    pub tags: Vec<String>,
    pub group: Option<String>,
    /// Optional bastion used to reach this host (ProxyJump).
    pub jump_host_id: Option<HostId>,
    /// `false` disables the interactive shell but keeps exec-only features.
    pub shell_enabled: bool,
    /// Per-host alert thresholds (ARK-310).
    pub alert_thresholds: AlertThresholds,
    pub password: Option<String>,
}

impl Command for CreateHost {
    type Output = HostId;
}

pub struct CreateHostHandler {
    hosts: Arc<dyn HostRepository>,
    secrets: Arc<dyn SecretStore>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
}

impl CreateHostHandler {
    pub fn new(
        hosts: Arc<dyn HostRepository>,
        secrets: Arc<dyn SecretStore>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> Self {
        Self { hosts, secrets, clock, ids }
    }
}

impl CommandHandler<CreateHost> for CreateHostHandler {
    fn handle(&self, command: CreateHost) -> Result<HostId, ApplicationError> {
        if command.auth.requires_password()
            && command.password.as_deref().is_none_or(|password| password.is_empty())
        {
            return Err(ApplicationError::PasswordRequired);
        }

        let id = self.ids.host_id();
        let mut host = Host::create(
            id,
            NewHost {
                name: command.name,
                hostname: command.hostname,
                port: command.port,
                username: command.username,
                auth: command.auth,
                tags: command.tags,
                group: command.group,
                jump_host_id: command.jump_host_id,
                shell_enabled: command.shell_enabled,
            },
            self.clock.now(),
        )?;
        host.set_alert_thresholds(command.alert_thresholds, self.clock.now());

        if let Some(existing) = self.hosts.list()?.into_iter().find(|existing| {
            existing.hostname() == host.hostname()
                && existing.port() == host.port()
                && existing.username() == host.username()
        }) {
            return Err(ApplicationError::DuplicateHost {
                name: existing.name().to_owned(),
                hostname: host.hostname().to_owned(),
                port: host.port(),
                username: host.username().to_owned(),
            });
        }

        self.hosts.save(&host)?;

        if let Some(password) = command.password {
            if !password.is_empty() {
                self.secrets.set_password(id, &password)?;
            }
        }
        Ok(id)
    }
}

/// Updates an existing endpoint.
#[derive(Debug, Clone)]
pub struct UpdateHost {
    pub id: HostId,
    pub name: String,
    pub hostname: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthMethod,
    pub tags: Vec<String>,
    pub group: Option<String>,
    pub jump_host_id: Option<HostId>,
    pub shell_enabled: bool,
    pub alert_thresholds: AlertThresholds,
    pub password: Option<String>,
}

impl Command for UpdateHost {
    type Output = ();
}

pub struct UpdateHostHandler {
    hosts: Arc<dyn HostRepository>,
    secrets: Arc<dyn SecretStore>,
    clock: Arc<dyn Clock>,
}

impl UpdateHostHandler {
    pub fn new(
        hosts: Arc<dyn HostRepository>,
        secrets: Arc<dyn SecretStore>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self { hosts, secrets, clock }
    }
}

impl CommandHandler<UpdateHost> for UpdateHostHandler {
    fn handle(&self, command: UpdateHost) -> Result<(), ApplicationError> {
        let mut host =
            self.hosts.find_by_id(command.id)?.ok_or(ApplicationError::HostNotFound(command.id))?;

        if command.auth.requires_password() {
            let has_existing = self.secrets.get_password(command.id)?.is_some();
            match command.password.as_deref() {
                Some(password) if !password.is_empty() => {
                    self.secrets.set_password(command.id, password)?;
                }
                _ if !has_existing => return Err(ApplicationError::PasswordRequired),
                _ => {}
            }
        } else {
            self.secrets.delete_password(command.id)?;
        }

        host.apply_update(
            HostUpdate {
                name: command.name,
                hostname: command.hostname,
                port: command.port,
                username: command.username,
                auth: command.auth,
                tags: command.tags,
                group: command.group,
                jump_host_id: command.jump_host_id,
                shell_enabled: command.shell_enabled,
            },
            self.clock.now(),
        )?;
        host.set_alert_thresholds(command.alert_thresholds, self.clock.now());
        self.hosts.save(&host)?;
        Ok(())
    }
}

/// Duplicates a host (including its stored secret) under a new identity.
#[derive(Debug, Clone)]
pub struct DuplicateHost {
    pub id: HostId,
    pub name: String,
}

impl Command for DuplicateHost {
    type Output = HostId;
}

pub struct DuplicateHostHandler {
    hosts: Arc<dyn HostRepository>,
    secrets: Arc<dyn SecretStore>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
}

impl DuplicateHostHandler {
    pub fn new(
        hosts: Arc<dyn HostRepository>,
        secrets: Arc<dyn SecretStore>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> Self {
        Self { hosts, secrets, clock, ids }
    }
}

impl CommandHandler<DuplicateHost> for DuplicateHostHandler {
    fn handle(&self, command: DuplicateHost) -> Result<HostId, ApplicationError> {
        let original =
            self.hosts.find_by_id(command.id)?.ok_or(ApplicationError::HostNotFound(command.id))?;

        let new_id = self.ids.host_id();
        let copy = original.duplicate(new_id, command.name, self.clock.now())?;
        self.hosts.save(&copy)?;

        if let Some(password) = self.secrets.get_password(command.id)? {
            self.secrets.set_password(new_id, &password)?;
        }
        Ok(new_id)
    }
}

/// Deletes a host and its stored secret.
#[derive(Debug, Clone)]
pub struct DeleteHost {
    pub id: HostId,
}

impl Command for DeleteHost {
    type Output = ();
}

pub struct DeleteHostHandler {
    hosts: Arc<dyn HostRepository>,
    secrets: Arc<dyn SecretStore>,
}

impl DeleteHostHandler {
    pub fn new(hosts: Arc<dyn HostRepository>, secrets: Arc<dyn SecretStore>) -> Self {
        Self { hosts, secrets }
    }
}

impl CommandHandler<DeleteHost> for DeleteHostHandler {
    fn handle(&self, command: DeleteHost) -> Result<(), ApplicationError> {
        self.hosts.delete(command.id)?;
        self.secrets.delete_password(command.id)?;
        Ok(())
    }
}

/// Marks or clears the favorite flag of a saved host.
#[derive(Debug, Clone)]
pub struct SetFavoriteHost {
    pub id: HostId,
    pub favorite: bool,
}

impl Command for SetFavoriteHost {
    type Output = ();
}

pub struct SetFavoriteHostHandler {
    hosts: Arc<dyn HostRepository>,
    clock: Arc<dyn Clock>,
}

impl SetFavoriteHostHandler {
    pub fn new(hosts: Arc<dyn HostRepository>, clock: Arc<dyn Clock>) -> Self {
        Self { hosts, clock }
    }
}

impl CommandHandler<SetFavoriteHost> for SetFavoriteHostHandler {
    fn handle(&self, command: SetFavoriteHost) -> Result<(), ApplicationError> {
        let mut host =
            self.hosts.find_by_id(command.id)?.ok_or(ApplicationError::HostNotFound(command.id))?;
        host.set_favorite(command.favorite, self.clock.now());
        self.hosts.save(&host)?;
        Ok(())
    }
}

/// Outcome of an SSH config import.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub imported: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

/// Imports the hosts declared in an OpenSSH client configuration.
///
/// Imported hosts get the `ssh-config` tag, no group and no secret: only the
/// auth *method* (`Agent` or `PrivateKey`) is carried over.
#[derive(Debug, Clone)]
pub struct ImportSshConfig {
    pub path: Option<String>,
}

impl Command for ImportSshConfig {
    type Output = ImportReport;
}

pub struct ImportSshConfigHandler {
    ssh_config: Arc<dyn SshConfigImporter>,
    hosts: Arc<dyn HostRepository>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
}

impl ImportSshConfigHandler {
    pub fn new(
        ssh_config: Arc<dyn SshConfigImporter>,
        hosts: Arc<dyn HostRepository>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> Self {
        Self { ssh_config, hosts, clock, ids }
    }
}

impl CommandHandler<ImportSshConfig> for ImportSshConfigHandler {
    fn handle(&self, command: ImportSshConfig) -> Result<ImportReport, ApplicationError> {
        let path = command.path.as_deref().filter(|path| !path.trim().is_empty()).map(Path::new);
        let candidates = self
            .ssh_config
            .load(path)
            .map_err(|error| ApplicationError::InvalidInput(error.to_string()))?;

        let now = self.clock.now();
        let mut existing = self.hosts.list()?;
        let mut report = ImportReport::default();

        for candidate in candidates {
            let host = match Host::create(
                self.ids.host_id(),
                NewHost {
                    name: candidate.name.clone(),
                    hostname: candidate.hostname,
                    port: Some(candidate.port),
                    username: candidate.username,
                    auth: candidate.auth,
                    tags: vec!["ssh-config".to_owned()],
                    group: None,
                    jump_host_id: None,
                    shell_enabled: true,
                },
                now,
            ) {
                Ok(host) => host,
                Err(error) => {
                    report.errors.push(format!("{}: {error}", candidate.name));
                    continue;
                }
            };

            let duplicated = existing.iter().any(|saved| {
                saved.hostname() == host.hostname()
                    && saved.port() == host.port()
                    && saved.username() == host.username()
            });
            if duplicated {
                report.skipped += 1;
                continue;
            }

            match self.hosts.save(&host) {
                Ok(()) => {
                    report.imported += 1;
                    existing.push(host);
                }
                Err(error) => report.errors.push(format!("{}: {error}", candidate.name)),
            }
        }

        Ok(report)
    }
}

// ---------------------------------------------------------------------------
// Profile (onboarding)
// ---------------------------------------------------------------------------

/// Creates or updates the single local profile.
#[derive(Debug, Clone)]
pub struct SaveProfile {
    pub name: String,
    pub email: Option<String>,
    pub accent_hex: Option<String>,
}

impl Command for SaveProfile {
    type Output = arka_domain::ProfileId;
}

pub struct SaveProfileHandler {
    profiles: Arc<dyn ProfileRepository>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
}

impl SaveProfileHandler {
    pub fn new(
        profiles: Arc<dyn ProfileRepository>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> Self {
        Self { profiles, clock, ids }
    }
}

impl CommandHandler<SaveProfile> for SaveProfileHandler {
    fn handle(&self, command: SaveProfile) -> Result<arka_domain::ProfileId, ApplicationError> {
        let now = self.clock.now();
        let profile = match self.profiles.find()? {
            Some(mut profile) => {
                profile.update(command.name, command.email, command.accent_hex, now)?;
                profile
            }
            None => arka_domain::Profile::new(
                self.ids.profile_id(),
                command.name,
                command.email,
                command.accent_hex,
                now,
            )?,
        };
        self.profiles.save(&profile)?;
        Ok(profile.id())
    }
}

/// Updates the avatar options of the existing profile (ARK-402/403/404).
///
/// The UI resolves the local file metadata and writes the cached copy; the
/// command only persists the validated paths and the Gravatar switch.
#[derive(Debug, Clone)]
pub struct UpdateProfileAvatar {
    pub local_path: Option<String>,
    pub cache_path: Option<String>,
    pub use_gravatar: bool,
}

impl Command for UpdateProfileAvatar {
    type Output = ();
}

pub struct UpdateProfileAvatarHandler {
    profiles: Arc<dyn ProfileRepository>,
    clock: Arc<dyn Clock>,
}

impl UpdateProfileAvatarHandler {
    pub fn new(profiles: Arc<dyn ProfileRepository>, clock: Arc<dyn Clock>) -> Self {
        Self { profiles, clock }
    }
}

impl CommandHandler<UpdateProfileAvatar> for UpdateProfileAvatarHandler {
    fn handle(&self, command: UpdateProfileAvatar) -> Result<(), ApplicationError> {
        let now = self.clock.now();
        let mut profile = self
            .profiles
            .find()?
            .ok_or_else(|| ApplicationError::InvalidInput("todavía no hay perfil".to_owned()))?;
        profile.set_use_gravatar(command.use_gravatar, now);
        profile.set_local_avatar(command.local_path, command.cache_path, now)?;
        self.profiles.save(&profile)?;
        Ok(())
    }
}

/// Creates an additional profile and makes it active (ARK-405).
#[derive(Debug, Clone)]
pub struct CreateProfile {
    pub name: String,
    pub email: Option<String>,
    pub accent_hex: Option<String>,
}

impl Command for CreateProfile {
    type Output = arka_domain::ProfileId;
}

pub struct CreateProfileHandler {
    profiles: Arc<dyn ProfileRepository>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
}

impl CreateProfileHandler {
    pub fn new(
        profiles: Arc<dyn ProfileRepository>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> Self {
        Self { profiles, clock, ids }
    }
}

impl CommandHandler<CreateProfile> for CreateProfileHandler {
    fn handle(&self, command: CreateProfile) -> Result<arka_domain::ProfileId, ApplicationError> {
        let profile = arka_domain::Profile::new(
            self.ids.profile_id(),
            command.name,
            command.email,
            command.accent_hex,
            self.clock.now(),
        )?;
        self.profiles.save(&profile)?;
        self.profiles.set_active(Some(profile.id()))?;
        Ok(profile.id())
    }
}

/// Selects which saved profile is the active one (ARK-405).
#[derive(Debug, Clone, Copy)]
pub struct SetActiveProfile {
    pub id: arka_domain::ProfileId,
}

impl Command for SetActiveProfile {
    type Output = ();
}

pub struct SetActiveProfileHandler {
    profiles: Arc<dyn ProfileRepository>,
}

impl SetActiveProfileHandler {
    pub fn new(profiles: Arc<dyn ProfileRepository>) -> Self {
        Self { profiles }
    }
}

impl CommandHandler<SetActiveProfile> for SetActiveProfileHandler {
    fn handle(&self, command: SetActiveProfile) -> Result<(), ApplicationError> {
        let exists = self.profiles.list()?.iter().any(|profile| profile.id() == command.id);
        if !exists {
            return Err(ApplicationError::InvalidInput(format!(
                "no existe el perfil {}",
                command.id
            )));
        }
        self.profiles.set_active(Some(command.id))?;
        Ok(())
    }
}

/// Deletes one profile, refusing to remove the only one left (ARK-405).
#[derive(Debug, Clone, Copy)]
pub struct DeleteProfile {
    pub id: arka_domain::ProfileId,
}

impl Command for DeleteProfile {
    type Output = ();
}

pub struct DeleteProfileHandler {
    profiles: Arc<dyn ProfileRepository>,
}

impl DeleteProfileHandler {
    pub fn new(profiles: Arc<dyn ProfileRepository>) -> Self {
        Self { profiles }
    }
}

impl CommandHandler<DeleteProfile> for DeleteProfileHandler {
    fn handle(&self, command: DeleteProfile) -> Result<(), ApplicationError> {
        let saved = self.profiles.list()?;
        if !saved.iter().any(|profile| profile.id() == command.id) {
            return Err(ApplicationError::InvalidInput(format!(
                "no existe el perfil {}",
                command.id
            )));
        }
        if saved.len() <= 1 {
            return Err(ApplicationError::InvalidInput(
                "no se puede eliminar el único perfil".to_owned(),
            ));
        }
        let active = self.profiles.find()?.map(|profile| profile.id());
        self.profiles.delete(command.id)?;
        if active == Some(command.id) {
            if let Some(first) = self.profiles.list()?.first() {
                self.profiles.set_active(Some(first.id()))?;
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Terminal sessions
// ---------------------------------------------------------------------------

/// A freshly opened terminal.
pub struct TerminalOpened {
    pub session_id: SessionId,
    pub host_id: Option<HostId>,
    pub events: Receiver<TerminalEvent>,
}

impl std::fmt::Debug for TerminalOpened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalOpened")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

/// Opens an SSH shell for a saved host.
#[derive(Debug, Clone)]
pub struct ConnectHost {
    pub host_id: HostId,
    pub cols: u16,
    pub rows: u16,
}

impl Command for ConnectHost {
    type Output = TerminalOpened;
}

pub struct ConnectHostHandler {
    hosts: Arc<dyn HostRepository>,
    secrets: Arc<dyn SecretStore>,
    sessions: Arc<dyn SessionRepository>,
    terminal: Arc<dyn TerminalBackend>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
}

impl ConnectHostHandler {
    pub fn new(
        hosts: Arc<dyn HostRepository>,
        secrets: Arc<dyn SecretStore>,
        sessions: Arc<dyn SessionRepository>,
        terminal: Arc<dyn TerminalBackend>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> Self {
        Self { hosts, secrets, sessions, terminal, clock, ids }
    }
}

impl CommandHandler<ConnectHost> for ConnectHostHandler {
    fn handle(&self, command: ConnectHost) -> Result<TerminalOpened, ApplicationError> {
        let host = self
            .hosts
            .find_by_id(command.host_id)?
            .ok_or(ApplicationError::HostNotFound(command.host_id))?;

        let auth = match host.auth() {
            AuthMethod::Agent => RemoteAuth::Agent,
            AuthMethod::Password => RemoteAuth::Password(
                self.secrets
                    .get_password(command.host_id)?
                    .ok_or(ApplicationError::PasswordRequired)?
                    .into(),
            ),
            AuthMethod::PrivateKey { path } => RemoteAuth::PrivateKey { path: PathBuf::from(path) },
        };

        let session_id = self.ids.session_id();
        let now = self.clock.now();
        let mut session =
            Session::open(session_id, SessionTarget::Remote { host_id: command.host_id }, now);
        self.sessions.save(&session)?;

        let spec = TerminalSpec::Remote {
            host_id: command.host_id,
            hostname: host.hostname().to_owned(),
            port: host.port(),
            username: host.username().to_owned(),
            auth,
            cols: command.cols.max(1),
            rows: command.rows.max(1),
        };

        match self.terminal.open(session_id, spec) {
            Ok(events) => Ok(TerminalOpened { session_id, host_id: Some(command.host_id), events }),
            Err(error) => {
                session.mark_failed(self.clock.now());
                let _ = self.sessions.save(&session);
                Err(error.into())
            }
        }
    }
}

/// Opens an ephemeral SSH shell from `user@host:port` without saving a host.
///
/// The endpoint is validated through [`Host::create`] (so the same hostname,
/// port and username rules apply) but the aggregate is **not** persisted. The
/// resolved auth travels in the terminal spec and, through
/// `open_channel_with_auth`, into the SSH connection manager.
#[derive(Debug, Clone)]
pub struct QuickConnect {
    pub name: String,
    pub hostname: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthMethod,
    pub password: Option<String>,
    pub cols: u16,
    pub rows: u16,
}

impl Command for QuickConnect {
    type Output = TerminalOpened;
}

pub struct QuickConnectHandler {
    sessions: Arc<dyn SessionRepository>,
    terminal: Arc<dyn TerminalBackend>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
}

impl QuickConnectHandler {
    pub fn new(
        sessions: Arc<dyn SessionRepository>,
        terminal: Arc<dyn TerminalBackend>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> Self {
        Self { sessions, terminal, clock, ids }
    }
}

impl CommandHandler<QuickConnect> for QuickConnectHandler {
    fn handle(&self, command: QuickConnect) -> Result<TerminalOpened, ApplicationError> {
        if command.auth.requires_password()
            && command.password.as_deref().is_none_or(|password| password.is_empty())
        {
            return Err(ApplicationError::PasswordRequired);
        }

        let host_id = self.ids.host_id();
        let fallback_name = format!("{}@{}", command.username.trim(), command.hostname.trim());
        let name = if command.name.trim().is_empty() { fallback_name } else { command.name };
        let host = Host::create(
            host_id,
            NewHost {
                name,
                hostname: command.hostname,
                port: Some(command.port),
                username: command.username,
                auth: command.auth,
                tags: vec!["quick-connect".to_owned()],
                group: None,
                jump_host_id: None,
                shell_enabled: true,
            },
            self.clock.now(),
        )?;

        let auth = match host.auth() {
            AuthMethod::Password => RemoteAuth::Password(
                command.password.ok_or(ApplicationError::PasswordRequired)?.into(),
            ),
            AuthMethod::PrivateKey { path } => RemoteAuth::PrivateKey { path: PathBuf::from(path) },
            AuthMethod::Agent => RemoteAuth::Agent,
        };

        let session_id = self.ids.session_id();
        let mut session =
            Session::open(session_id, SessionTarget::Remote { host_id }, self.clock.now());
        self.sessions.save(&session)?;

        let spec = TerminalSpec::Remote {
            host_id,
            hostname: host.hostname().to_owned(),
            port: host.port(),
            username: host.username().to_owned(),
            auth,
            cols: command.cols.max(1),
            rows: command.rows.max(1),
        };

        match self.terminal.open(session_id, spec) {
            Ok(events) => Ok(TerminalOpened { session_id, host_id: Some(host_id), events }),
            Err(error) => {
                session.mark_failed(self.clock.now());
                let _ = self.sessions.save(&session);
                Err(error.into())
            }
        }
    }
}

/// Opens a local shell (the same terminal experience, no SSH).
#[derive(Debug, Clone)]
pub struct OpenLocalTerminal {
    pub cols: u16,
    pub rows: u16,
    pub shell: Option<String>,
}

impl Command for OpenLocalTerminal {
    type Output = TerminalOpened;
}

pub struct OpenLocalTerminalHandler {
    sessions: Arc<dyn SessionRepository>,
    terminal: Arc<dyn TerminalBackend>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
}

impl OpenLocalTerminalHandler {
    pub fn new(
        sessions: Arc<dyn SessionRepository>,
        terminal: Arc<dyn TerminalBackend>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> Self {
        Self { sessions, terminal, clock, ids }
    }
}

/// Shell used when `$SHELL` is unavailable. On Windows this is the system
/// command processor, which portable-pty runs through ConPTY.
fn default_shell() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMSPEC").unwrap_or_else(|_| "powershell.exe".to_owned())
    }
    #[cfg(not(windows))]
    {
        "/bin/bash".to_owned()
    }
}

impl CommandHandler<OpenLocalTerminal> for OpenLocalTerminalHandler {
    fn handle(&self, command: OpenLocalTerminal) -> Result<TerminalOpened, ApplicationError> {
        let session_id = self.ids.session_id();
        let mut session = Session::open(session_id, SessionTarget::Local, self.clock.now());
        self.sessions.save(&session)?;

        let shell = command
            .shell
            .filter(|shell| !shell.trim().is_empty())
            .or_else(|| std::env::var("SHELL").ok())
            .unwrap_or_else(default_shell);
        let spec = TerminalSpec::Local {
            shell,
            cwd: std::env::current_dir().ok(),
            cols: command.cols.max(1),
            rows: command.rows.max(1),
        };

        match self.terminal.open(session_id, spec) {
            Ok(events) => Ok(TerminalOpened { session_id, host_id: None, events }),
            Err(error) => {
                session.mark_failed(self.clock.now());
                let _ = self.sessions.save(&session);
                Err(error.into())
            }
        }
    }
}

/// Sends bytes (keystrokes, paste) to a running session.
#[derive(Debug, Clone)]
pub struct WriteToSession {
    pub session_id: SessionId,
    pub data: Vec<u8>,
}

impl Command for WriteToSession {
    type Output = ();
}

pub struct WriteToSessionHandler {
    terminal: Arc<dyn TerminalBackend>,
}

impl WriteToSessionHandler {
    pub fn new(terminal: Arc<dyn TerminalBackend>) -> Self {
        Self { terminal }
    }
}

impl CommandHandler<WriteToSession> for WriteToSessionHandler {
    fn handle(&self, command: WriteToSession) -> Result<(), ApplicationError> {
        self.terminal.write(command.session_id, &command.data)?;
        Ok(())
    }
}

/// Resizes the PTY of a running session.
#[derive(Debug, Clone)]
pub struct ResizeSession {
    pub session_id: SessionId,
    pub cols: u16,
    pub rows: u16,
}

impl Command for ResizeSession {
    type Output = ();
}

pub struct ResizeSessionHandler {
    terminal: Arc<dyn TerminalBackend>,
}

impl ResizeSessionHandler {
    pub fn new(terminal: Arc<dyn TerminalBackend>) -> Self {
        Self { terminal }
    }
}

impl CommandHandler<ResizeSession> for ResizeSessionHandler {
    fn handle(&self, command: ResizeSession) -> Result<(), ApplicationError> {
        self.terminal.resize(command.session_id, command.cols.max(1), command.rows.max(1))?;
        Ok(())
    }
}

/// Closes a session and updates its persisted state.
#[derive(Debug, Clone)]
pub struct CloseSession {
    pub session_id: SessionId,
}

impl Command for CloseSession {
    type Output = ();
}

pub struct CloseSessionHandler {
    sessions: Arc<dyn SessionRepository>,
    terminal: Arc<dyn TerminalBackend>,
    clock: Arc<dyn Clock>,
}

impl CloseSessionHandler {
    pub fn new(
        sessions: Arc<dyn SessionRepository>,
        terminal: Arc<dyn TerminalBackend>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self { sessions, terminal, clock }
    }
}

impl CommandHandler<CloseSession> for CloseSessionHandler {
    fn handle(&self, command: CloseSession) -> Result<(), ApplicationError> {
        self.terminal.close(command.session_id)?;
        let mut session = self
            .sessions
            .find(command.session_id)?
            .ok_or(ApplicationError::SessionNotFound(command.session_id))?;
        match session.close(self.clock.now()) {
            Ok(()) => {
                self.sessions.save(&session)?;
                Ok(())
            }
            Err(SessionError::AlreadyClosed) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

// ---------------------------------------------------------------------------
// Metrics and workspace
// ---------------------------------------------------------------------------

/// Probes CPU/RAM/latency, locally or over SSH.
#[derive(Debug, Clone)]
pub struct CollectMetrics {
    pub host_id: Option<HostId>,
}

impl Command for CollectMetrics {
    type Output = ServerMetrics;
}

pub struct CollectMetricsHandler {
    hosts: Arc<dyn HostRepository>,
    secrets: Arc<dyn SecretStore>,
    probe: Arc<dyn MetricsProbe>,
}

impl CollectMetricsHandler {
    pub fn new(
        hosts: Arc<dyn HostRepository>,
        secrets: Arc<dyn SecretStore>,
        probe: Arc<dyn MetricsProbe>,
    ) -> Self {
        Self { hosts, secrets, probe }
    }
}

impl CommandHandler<CollectMetrics> for CollectMetricsHandler {
    fn handle(&self, command: CollectMetrics) -> Result<ServerMetrics, ApplicationError> {
        let target = match command.host_id {
            None => MetricsTarget::Local,
            Some(host_id) => {
                let host = self
                    .hosts
                    .find_by_id(host_id)?
                    .ok_or(ApplicationError::HostNotFound(host_id))?;
                let password = if host.auth().requires_password() {
                    Some(
                        self.secrets
                            .get_password(host_id)?
                            .ok_or(ApplicationError::PasswordRequired)?,
                    )
                } else {
                    None
                };
                MetricsTarget::Remote { host: Box::new(host), password }
            }
        };
        self.probe.probe(&target).map_err(Into::into)
    }
}

/// Detects whether a directory is inside a git repository.
#[derive(Debug, Clone)]
pub struct InspectWorkspace {
    pub path: String,
}

impl Command for InspectWorkspace {
    type Output = WorkspaceContext;
}

pub struct InspectWorkspaceHandler {
    inspector: Arc<dyn WorkspaceInspector>,
}

impl InspectWorkspaceHandler {
    pub fn new(inspector: Arc<dyn WorkspaceInspector>) -> Self {
        Self { inspector }
    }
}

impl CommandHandler<InspectWorkspace> for InspectWorkspaceHandler {
    fn handle(&self, command: InspectWorkspace) -> Result<WorkspaceContext, ApplicationError> {
        self.inspector.inspect(std::path::Path::new(&command.path)).map_err(Into::into)
    }
}

/// Detects whether a remote directory is inside a git repository.
#[derive(Debug, Clone)]
pub struct InspectRemoteWorkspace {
    pub host_id: HostId,
    pub path: String,
}

impl Command for InspectRemoteWorkspace {
    type Output = WorkspaceContext;
}

pub struct InspectRemoteWorkspaceHandler {
    hosts: Arc<dyn HostRepository>,
    inspector: Arc<dyn RemoteWorkspaceInspector>,
}

impl InspectRemoteWorkspaceHandler {
    pub fn new(
        hosts: Arc<dyn HostRepository>,
        inspector: Arc<dyn RemoteWorkspaceInspector>,
    ) -> Self {
        Self { hosts, inspector }
    }
}

impl CommandHandler<InspectRemoteWorkspace> for InspectRemoteWorkspaceHandler {
    fn handle(
        &self,
        command: InspectRemoteWorkspace,
    ) -> Result<WorkspaceContext, ApplicationError> {
        let host = self
            .hosts
            .find_by_id(command.host_id)?
            .ok_or(ApplicationError::HostNotFound(command.host_id))?;
        self.inspector.inspect(&host, &command.path).map_err(Into::into)
    }
}

// ---------------------------------------------------------------------------
// Local git operations (ARK-602)
// ---------------------------------------------------------------------------

/// Lists the staged, unstaged and untracked paths of a local repository.
#[derive(Debug, Clone)]
pub struct GitStatus {
    pub root: String,
}

impl Command for GitStatus {
    type Output = Vec<GitFileChange>;
}

pub struct GitStatusHandler {
    git: Arc<dyn GitOperations>,
}

impl GitStatusHandler {
    pub fn new(git: Arc<dyn GitOperations>) -> Self {
        Self { git }
    }
}

impl CommandHandler<GitStatus> for GitStatusHandler {
    fn handle(&self, command: GitStatus) -> Result<Vec<GitFileChange>, ApplicationError> {
        self.git.status(&command.root).map_err(git_error)
    }
}

/// Returns the unified diff of one file, staged or in the working tree.
#[derive(Debug, Clone)]
pub struct GitDiff {
    pub root: String,
    pub file: String,
    pub staged: bool,
}

impl Command for GitDiff {
    type Output = String;
}

pub struct GitDiffHandler {
    git: Arc<dyn GitOperations>,
}

impl GitDiffHandler {
    pub fn new(git: Arc<dyn GitOperations>) -> Self {
        Self { git }
    }
}

impl CommandHandler<GitDiff> for GitDiffHandler {
    fn handle(&self, command: GitDiff) -> Result<String, ApplicationError> {
        self.git.diff(&command.root, &command.file, command.staged).map_err(git_error)
    }
}

/// Adds one file to the index.
#[derive(Debug, Clone)]
pub struct GitStage {
    pub root: String,
    pub file: String,
}

impl Command for GitStage {
    type Output = ();
}

pub struct GitStageHandler {
    git: Arc<dyn GitOperations>,
}

impl GitStageHandler {
    pub fn new(git: Arc<dyn GitOperations>) -> Self {
        Self { git }
    }
}

impl CommandHandler<GitStage> for GitStageHandler {
    fn handle(&self, command: GitStage) -> Result<(), ApplicationError> {
        self.git.stage(&command.root, &command.file).map_err(git_error)
    }
}

/// Removes one file from the index without touching the working tree.
#[derive(Debug, Clone)]
pub struct GitUnstage {
    pub root: String,
    pub file: String,
}

impl Command for GitUnstage {
    type Output = ();
}

pub struct GitUnstageHandler {
    git: Arc<dyn GitOperations>,
}

impl GitUnstageHandler {
    pub fn new(git: Arc<dyn GitOperations>) -> Self {
        Self { git }
    }
}

impl CommandHandler<GitUnstage> for GitUnstageHandler {
    fn handle(&self, command: GitUnstage) -> Result<(), ApplicationError> {
        self.git.unstage(&command.root, &command.file).map_err(git_error)
    }
}

/// Commits the staged changes with the given message.
#[derive(Debug, Clone)]
pub struct GitCommit {
    pub root: String,
    pub message: String,
}

impl Command for GitCommit {
    type Output = String;
}

pub struct GitCommitHandler {
    git: Arc<dyn GitOperations>,
}

impl GitCommitHandler {
    pub fn new(git: Arc<dyn GitOperations>) -> Self {
        Self { git }
    }
}

impl CommandHandler<GitCommit> for GitCommitHandler {
    fn handle(&self, command: GitCommit) -> Result<String, ApplicationError> {
        self.git.commit(&command.root, &command.message).map_err(git_error)
    }
}

fn git_error(error: GitOpsError) -> ApplicationError {
    ApplicationError::InvalidInput(error.to_string())
}

/// Lists the local branches of a repository.
#[derive(Debug, Clone)]
pub struct GitBranches {
    pub root: String,
}

impl Command for GitBranches {
    type Output = Vec<GitBranch>;
}

pub struct GitBranchesHandler {
    git: Arc<dyn GitOperations>,
}

impl GitBranchesHandler {
    pub fn new(git: Arc<dyn GitOperations>) -> Self {
        Self { git }
    }
}

impl CommandHandler<GitBranches> for GitBranchesHandler {
    fn handle(&self, command: GitBranches) -> Result<Vec<GitBranch>, ApplicationError> {
        self.git.branches(&command.root).map_err(git_error)
    }
}

/// Switches to a branch, optionally creating it first.
#[derive(Debug, Clone)]
pub struct GitCheckout {
    pub root: String,
    pub branch: String,
    pub create: bool,
}

impl Command for GitCheckout {
    type Output = ();
}

pub struct GitCheckoutHandler {
    git: Arc<dyn GitOperations>,
}

impl GitCheckoutHandler {
    pub fn new(git: Arc<dyn GitOperations>) -> Self {
        Self { git }
    }
}

impl CommandHandler<GitCheckout> for GitCheckoutHandler {
    fn handle(&self, command: GitCheckout) -> Result<(), ApplicationError> {
        if command.branch.trim().is_empty() {
            return Err(ApplicationError::InvalidInput(
                "el nombre de la rama no puede estar vacío".to_owned(),
            ));
        }
        self.git.checkout(&command.root, &command.branch, command.create).map_err(git_error)
    }
}

/// Lists the worktrees linked to a local repository (ARK-606).
#[derive(Debug, Clone)]
pub struct GitWorktrees {
    pub root: String,
}

impl Command for GitWorktrees {
    type Output = Vec<GitWorktree>;
}

pub struct GitWorktreesHandler {
    git: Arc<dyn GitOperations>,
}

impl GitWorktreesHandler {
    pub fn new(git: Arc<dyn GitOperations>) -> Self {
        Self { git }
    }
}

impl CommandHandler<GitWorktrees> for GitWorktreesHandler {
    fn handle(&self, command: GitWorktrees) -> Result<Vec<GitWorktree>, ApplicationError> {
        self.git.worktrees(&command.root).map_err(git_error)
    }
}

/// Adds a worktree, optionally creating its branch (ARK-606).
#[derive(Debug, Clone)]
pub struct GitWorktreeAdd {
    pub root: String,
    pub path: String,
    pub branch: Option<String>,
    pub create_branch: bool,
}

impl Command for GitWorktreeAdd {
    type Output = ();
}

pub struct GitWorktreeAddHandler {
    git: Arc<dyn GitOperations>,
}

impl GitWorktreeAddHandler {
    pub fn new(git: Arc<dyn GitOperations>) -> Self {
        Self { git }
    }
}

impl CommandHandler<GitWorktreeAdd> for GitWorktreeAddHandler {
    fn handle(&self, command: GitWorktreeAdd) -> Result<(), ApplicationError> {
        if command.path.trim().is_empty() {
            return Err(ApplicationError::InvalidInput(
                "la ruta del worktree no puede estar vacía".to_owned(),
            ));
        }
        let branch = command.branch.as_deref().map(str::trim).filter(|branch| !branch.is_empty());
        if command.create_branch && branch.is_none() {
            return Err(ApplicationError::InvalidInput(
                "hay que indicar la rama del worktree nuevo".to_owned(),
            ));
        }
        self.git
            .add_worktree(&command.root, &command.path, branch, command.create_branch)
            .map_err(git_error)
    }
}

/// Removes a linked worktree (ARK-606).
#[derive(Debug, Clone)]
pub struct GitWorktreeRemove {
    pub root: String,
    pub path: String,
    pub force: bool,
}

impl Command for GitWorktreeRemove {
    type Output = ();
}

pub struct GitWorktreeRemoveHandler {
    git: Arc<dyn GitOperations>,
}

impl GitWorktreeRemoveHandler {
    pub fn new(git: Arc<dyn GitOperations>) -> Self {
        Self { git }
    }
}

impl CommandHandler<GitWorktreeRemove> for GitWorktreeRemoveHandler {
    fn handle(&self, command: GitWorktreeRemove) -> Result<(), ApplicationError> {
        if command.path.trim().is_empty() {
            return Err(ApplicationError::InvalidInput(
                "la ruta del worktree no puede estar vacía".to_owned(),
            ));
        }
        self.git.remove_worktree(&command.root, &command.path, command.force).map_err(git_error)
    }
}

/// Lists the submodules of a local repository (ARK-607).
#[derive(Debug, Clone)]
pub struct GitSubmodules {
    pub root: String,
}

impl Command for GitSubmodules {
    type Output = Vec<GitSubmodule>;
}

pub struct GitSubmodulesHandler {
    git: Arc<dyn GitOperations>,
}

impl GitSubmodulesHandler {
    pub fn new(git: Arc<dyn GitOperations>) -> Self {
        Self { git }
    }
}

impl CommandHandler<GitSubmodules> for GitSubmodulesHandler {
    fn handle(&self, command: GitSubmodules) -> Result<Vec<GitSubmodule>, ApplicationError> {
        self.git.submodules(&command.root).map_err(git_error)
    }
}

/// Initializes and checks out the recorded submodule commits (ARK-607).
#[derive(Debug, Clone)]
pub struct GitSubmoduleUpdate {
    pub root: String,
    pub init: bool,
    pub recursive: bool,
}

impl Command for GitSubmoduleUpdate {
    type Output = ();
}

pub struct GitSubmoduleUpdateHandler {
    git: Arc<dyn GitOperations>,
}

impl GitSubmoduleUpdateHandler {
    pub fn new(git: Arc<dyn GitOperations>) -> Self {
        Self { git }
    }
}

impl CommandHandler<GitSubmoduleUpdate> for GitSubmoduleUpdateHandler {
    fn handle(&self, command: GitSubmoduleUpdate) -> Result<(), ApplicationError> {
        self.git
            .update_submodules(&command.root, command.init, command.recursive)
            .map_err(git_error)
    }
}

// ---------------------------------------------------------------------------
// Reusable command snippets
// ---------------------------------------------------------------------------

/// Saves a new reusable command snippet.
#[derive(Debug, Clone)]
pub struct CreateSnippet {
    pub name: String,
    pub command: String,
    pub tags: Vec<String>,
}

impl Command for CreateSnippet {
    type Output = SnippetId;
}

pub struct CreateSnippetHandler {
    snippets: Arc<dyn SnippetRepository>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
}

impl CreateSnippetHandler {
    pub fn new(
        snippets: Arc<dyn SnippetRepository>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> Self {
        Self { snippets, clock, ids }
    }
}

impl CommandHandler<CreateSnippet> for CreateSnippetHandler {
    fn handle(&self, command: CreateSnippet) -> Result<SnippetId, ApplicationError> {
        let snippet = Snippet::create(
            self.ids.snippet_id(),
            command.name,
            command.command,
            command.tags,
            self.clock.now(),
        )
        .map_err(|error| ApplicationError::InvalidInput(error.to_string()))?;
        self.snippets.save(&snippet)?;
        Ok(snippet.id())
    }
}

/// Updates the name, command and tags of a saved snippet.
#[derive(Debug, Clone)]
pub struct UpdateSnippet {
    pub id: SnippetId,
    pub name: String,
    pub command: String,
    pub tags: Vec<String>,
}

impl Command for UpdateSnippet {
    type Output = ();
}

pub struct UpdateSnippetHandler {
    snippets: Arc<dyn SnippetRepository>,
    clock: Arc<dyn Clock>,
}

impl UpdateSnippetHandler {
    pub fn new(snippets: Arc<dyn SnippetRepository>, clock: Arc<dyn Clock>) -> Self {
        Self { snippets, clock }
    }
}

impl CommandHandler<UpdateSnippet> for UpdateSnippetHandler {
    fn handle(&self, command: UpdateSnippet) -> Result<(), ApplicationError> {
        let mut snippet = self.snippets.find_by_id(command.id)?.ok_or_else(|| {
            ApplicationError::InvalidInput(format!("no existe el snippet {}", command.id))
        })?;
        snippet
            .apply_update(command.name, command.command, command.tags, self.clock.now())
            .map_err(|error| ApplicationError::InvalidInput(error.to_string()))?;
        self.snippets.save(&snippet)?;
        Ok(())
    }
}

/// Deletes a reusable command snippet.
#[derive(Debug, Clone, Copy)]
pub struct DeleteSnippet {
    pub id: SnippetId,
}

impl Command for DeleteSnippet {
    type Output = ();
}

pub struct DeleteSnippetHandler {
    snippets: Arc<dyn SnippetRepository>,
}

impl DeleteSnippetHandler {
    pub fn new(snippets: Arc<dyn SnippetRepository>) -> Self {
        Self { snippets }
    }
}

impl CommandHandler<DeleteSnippet> for DeleteSnippetHandler {
    fn handle(&self, command: DeleteSnippet) -> Result<(), ApplicationError> {
        self.snippets.delete(command.id)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Vault export/import (ARK-105, ARK-702)
// ---------------------------------------------------------------------------

/// Outcome of a successful vault export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    pub hosts: usize,
    pub snippets: usize,
    pub has_profile: bool,
    pub path: String,
}

/// Exports the local vault (hosts, snippets and profile) without secrets.
#[derive(Debug, Clone, Copy)]
pub struct ExportVault {}

impl Command for ExportVault {
    type Output = ExportReport;
}

pub struct ExportVaultHandler {
    hosts: Arc<dyn HostRepository>,
    snippets: Arc<dyn SnippetRepository>,
    profiles: Arc<dyn ProfileRepository>,
    vault: Arc<dyn VaultStore>,
    clock: Arc<dyn Clock>,
}

impl ExportVaultHandler {
    pub fn new(
        hosts: Arc<dyn HostRepository>,
        snippets: Arc<dyn SnippetRepository>,
        profiles: Arc<dyn ProfileRepository>,
        vault: Arc<dyn VaultStore>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self { hosts, snippets, profiles, vault, clock }
    }
}

impl CommandHandler<ExportVault> for ExportVaultHandler {
    fn handle(&self, _command: ExportVault) -> Result<ExportReport, ApplicationError> {
        let hosts = self.hosts.list()?;
        let snippets = self.snippets.list()?;
        let profile = self.profiles.find()?;

        let document = VaultDocument {
            version: VAULT_VERSION,
            exported_at: self.clock.now().to_rfc3339(),
            hosts: hosts.iter().map(vault_host_from).collect(),
            snippets: snippets.iter().map(vault_snippet_from).collect(),
            profile: profile.as_ref().map(vault_profile_from),
        };
        let report = ExportReport {
            hosts: document.hosts.len(),
            snippets: document.snippets.len(),
            has_profile: document.profile.is_some(),
            path: self.vault.location(),
        };

        self.vault.write(&document).map_err(vault_error)?;
        Ok(report)
    }
}

/// Outcome of a vault import. Invalid items are counted in `errors` instead of
/// aborting the whole operation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VaultImportReport {
    pub hosts_imported: usize,
    pub hosts_skipped: usize,
    pub snippets_imported: usize,
    pub snippets_skipped: usize,
    pub profile_imported: bool,
    pub errors: Vec<String>,
}

/// Imports the portable vault document.
///
/// Existing endpoints (`hostname`, `port`, `username`) and snippets with the
/// same name and command are skipped. The profile is imported when there is no
/// local profile yet, or when `replace_profile` is set.
#[derive(Debug, Clone, Copy)]
pub struct ImportVault {
    pub replace_profile: bool,
}

impl Command for ImportVault {
    type Output = VaultImportReport;
}

pub struct ImportVaultHandler {
    hosts: Arc<dyn HostRepository>,
    snippets: Arc<dyn SnippetRepository>,
    profiles: Arc<dyn ProfileRepository>,
    vault: Arc<dyn VaultStore>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
}

impl ImportVaultHandler {
    pub fn new(
        hosts: Arc<dyn HostRepository>,
        snippets: Arc<dyn SnippetRepository>,
        profiles: Arc<dyn ProfileRepository>,
        vault: Arc<dyn VaultStore>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> Self {
        Self { hosts, snippets, profiles, vault, clock, ids }
    }
}

impl CommandHandler<ImportVault> for ImportVaultHandler {
    fn handle(&self, command: ImportVault) -> Result<VaultImportReport, ApplicationError> {
        let document = self.vault.read().map_err(vault_error)?;
        if document.version != VAULT_VERSION {
            return Err(ApplicationError::InvalidInput(format!(
                "versión de vault no soportada: {}",
                document.version
            )));
        }

        let now = self.clock.now();
        let mut report = VaultImportReport::default();
        let mut existing_hosts = self.hosts.list()?;

        for candidate in document.hosts {
            let label = candidate.name.clone();
            let host = match Host::create(
                self.ids.host_id(),
                NewHost {
                    name: candidate.name,
                    hostname: candidate.hostname,
                    port: Some(candidate.port),
                    username: candidate.username,
                    auth: candidate.auth,
                    tags: candidate.tags,
                    group: candidate.group,
                    jump_host_id: None,
                    shell_enabled: true,
                },
                now,
            ) {
                Ok(host) => host,
                Err(error) => {
                    report.errors.push(format!("{label}: {error}"));
                    continue;
                }
            };

            let duplicated = existing_hosts.iter().any(|saved| {
                saved.hostname() == host.hostname()
                    && saved.port() == host.port()
                    && saved.username() == host.username()
            });
            if duplicated {
                report.hosts_skipped += 1;
                continue;
            }

            let mut host = host;
            if candidate.favorite {
                host.set_favorite(true, now);
            }
            match self.hosts.save(&host) {
                Ok(()) => {
                    report.hosts_imported += 1;
                    existing_hosts.push(host);
                }
                Err(error) => report.errors.push(format!("{label}: {error}")),
            }
        }

        let mut existing_snippets = self.snippets.list()?;
        for candidate in document.snippets {
            let label = candidate.name.clone();
            let snippet = match Snippet::create(
                self.ids.snippet_id(),
                candidate.name,
                candidate.command,
                candidate.tags,
                now,
            ) {
                Ok(snippet) => snippet,
                Err(error) => {
                    report.errors.push(format!("{label}: {error}"));
                    continue;
                }
            };

            let duplicated = existing_snippets.iter().any(|saved| {
                saved.name() == snippet.name() && saved.command() == snippet.command()
            });
            if duplicated {
                report.snippets_skipped += 1;
                continue;
            }

            match self.snippets.save(&snippet) {
                Ok(()) => {
                    report.snippets_imported += 1;
                    existing_snippets.push(snippet);
                }
                Err(error) => report.errors.push(format!("{label}: {error}")),
            }
        }

        if let Some(candidate) = document.profile {
            let current = self.profiles.find()?;
            if current.is_none() || command.replace_profile {
                let result = match current {
                    Some(mut profile) => profile
                        .update(candidate.name, candidate.email, candidate.accent, now)
                        .map(|()| profile),
                    None => arka_domain::Profile::new(
                        self.ids.profile_id(),
                        candidate.name,
                        candidate.email,
                        candidate.accent,
                        now,
                    ),
                };
                match result {
                    Ok(profile) => match self.profiles.save(&profile) {
                        Ok(()) => report.profile_imported = true,
                        Err(error) => report.errors.push(format!("perfil: {error}")),
                    },
                    Err(error) => report.errors.push(format!("perfil: {error}")),
                }
            }
        }

        Ok(report)
    }
}

fn vault_host_from(host: &Host) -> VaultHost {
    VaultHost {
        name: host.name().to_owned(),
        hostname: host.hostname().to_owned(),
        port: host.port(),
        username: host.username().to_owned(),
        auth: host.auth().clone(),
        tags: host.tags().map(str::to_owned).collect(),
        group: host.group().map(str::to_owned),
        favorite: host.is_favorite(),
    }
}

fn vault_snippet_from(snippet: &Snippet) -> VaultSnippet {
    VaultSnippet {
        name: snippet.name().to_owned(),
        command: snippet.command().to_owned(),
        tags: snippet.tags().to_vec(),
    }
}

fn vault_profile_from(profile: &arka_domain::Profile) -> VaultProfile {
    VaultProfile {
        name: profile.name().to_owned(),
        email: profile.email().map(str::to_owned),
        accent: Some(profile.accent().to_hex()),
    }
}

fn vault_error(error: VaultError) -> ApplicationError {
    ApplicationError::InvalidInput(error.to_string())
}

// ---------------------------------------------------------------------------
// SFTP file transfer (ARK-111)
// ---------------------------------------------------------------------------

/// Loads a saved host or returns a Spanish not-found error.
fn load_host(hosts: &dyn HostRepository, id: HostId) -> Result<Host, ApplicationError> {
    hosts.find_by_id(id)?.ok_or(ApplicationError::HostNotFound(id))
}

/// Maps an SFTP failure into the command error surface.
fn transfer_error(error: FileTransferError) -> ApplicationError {
    ApplicationError::InvalidInput(error.to_string())
}

/// Lists one remote directory.
#[derive(Debug, Clone)]
pub struct SftpList {
    pub host_id: HostId,
    pub path: String,
}

impl Command for SftpList {
    type Output = Vec<RemoteEntry>;
}

pub struct SftpListHandler {
    hosts: Arc<dyn HostRepository>,
    transfer: Arc<dyn FileTransfer>,
}

impl SftpListHandler {
    pub fn new(hosts: Arc<dyn HostRepository>, transfer: Arc<dyn FileTransfer>) -> Self {
        Self { hosts, transfer }
    }
}

impl CommandHandler<SftpList> for SftpListHandler {
    fn handle(&self, command: SftpList) -> Result<Vec<RemoteEntry>, ApplicationError> {
        validate_remote_path(&command.path).map_err(transfer_error)?;
        let host = load_host(self.hosts.as_ref(), command.host_id)?;
        self.transfer.list(&host, &command.path).map_err(transfer_error)
    }
}

/// Reads a remote file, at most `max_bytes` (default 4 MiB, hard cap 16 MiB).
#[derive(Debug, Clone)]
pub struct SftpRead {
    pub host_id: HostId,
    pub path: String,
    pub max_bytes: Option<u64>,
}

impl Command for SftpRead {
    type Output = Vec<u8>;
}

pub struct SftpReadHandler {
    hosts: Arc<dyn HostRepository>,
    transfer: Arc<dyn FileTransfer>,
}

impl SftpReadHandler {
    pub fn new(hosts: Arc<dyn HostRepository>, transfer: Arc<dyn FileTransfer>) -> Self {
        Self { hosts, transfer }
    }
}

impl CommandHandler<SftpRead> for SftpReadHandler {
    fn handle(&self, command: SftpRead) -> Result<Vec<u8>, ApplicationError> {
        validate_remote_path(&command.path).map_err(transfer_error)?;
        let limit = clamp_read_limit(command.max_bytes.unwrap_or(DEFAULT_FILE_READ_LIMIT));
        let host = load_host(self.hosts.as_ref(), command.host_id)?;
        self.transfer.read(&host, &command.path, limit).map_err(transfer_error)
    }
}

/// Writes or truncates a remote file.
#[derive(Debug, Clone)]
pub struct SftpWrite {
    pub host_id: HostId,
    pub path: String,
    pub data: Vec<u8>,
}

impl Command for SftpWrite {
    type Output = ();
}

pub struct SftpWriteHandler {
    hosts: Arc<dyn HostRepository>,
    transfer: Arc<dyn FileTransfer>,
}

impl SftpWriteHandler {
    pub fn new(hosts: Arc<dyn HostRepository>, transfer: Arc<dyn FileTransfer>) -> Self {
        Self { hosts, transfer }
    }
}

impl CommandHandler<SftpWrite> for SftpWriteHandler {
    fn handle(&self, command: SftpWrite) -> Result<(), ApplicationError> {
        validate_remote_path(&command.path).map_err(transfer_error)?;
        let host = load_host(self.hosts.as_ref(), command.host_id)?;
        self.transfer.write(&host, &command.path, &command.data).map_err(transfer_error)
    }
}

/// Creates a remote directory.
#[derive(Debug, Clone)]
pub struct SftpMkdir {
    pub host_id: HostId,
    pub path: String,
}

impl Command for SftpMkdir {
    type Output = ();
}

pub struct SftpMkdirHandler {
    hosts: Arc<dyn HostRepository>,
    transfer: Arc<dyn FileTransfer>,
}

impl SftpMkdirHandler {
    pub fn new(hosts: Arc<dyn HostRepository>, transfer: Arc<dyn FileTransfer>) -> Self {
        Self { hosts, transfer }
    }
}

impl CommandHandler<SftpMkdir> for SftpMkdirHandler {
    fn handle(&self, command: SftpMkdir) -> Result<(), ApplicationError> {
        validate_remote_path(&command.path).map_err(transfer_error)?;
        let host = load_host(self.hosts.as_ref(), command.host_id)?;
        self.transfer.mkdir(&host, &command.path).map_err(transfer_error)
    }
}

/// Renames or moves a remote file or directory.
#[derive(Debug, Clone)]
pub struct SftpRename {
    pub host_id: HostId,
    pub from: String,
    pub to: String,
}

impl Command for SftpRename {
    type Output = ();
}

pub struct SftpRenameHandler {
    hosts: Arc<dyn HostRepository>,
    transfer: Arc<dyn FileTransfer>,
}

impl SftpRenameHandler {
    pub fn new(hosts: Arc<dyn HostRepository>, transfer: Arc<dyn FileTransfer>) -> Self {
        Self { hosts, transfer }
    }
}

impl CommandHandler<SftpRename> for SftpRenameHandler {
    fn handle(&self, command: SftpRename) -> Result<(), ApplicationError> {
        validate_remote_path(&command.from).map_err(transfer_error)?;
        validate_remote_path(&command.to).map_err(transfer_error)?;
        let host = load_host(self.hosts.as_ref(), command.host_id)?;
        self.transfer.rename(&host, &command.from, &command.to).map_err(transfer_error)
    }
}

/// Deletes a remote file or, when `is_dir` is set, a directory.
#[derive(Debug, Clone)]
pub struct SftpDelete {
    pub host_id: HostId,
    pub path: String,
    pub is_dir: bool,
}

impl Command for SftpDelete {
    type Output = ();
}

pub struct SftpDeleteHandler {
    hosts: Arc<dyn HostRepository>,
    transfer: Arc<dyn FileTransfer>,
}

impl SftpDeleteHandler {
    pub fn new(hosts: Arc<dyn HostRepository>, transfer: Arc<dyn FileTransfer>) -> Self {
        Self { hosts, transfer }
    }
}

impl CommandHandler<SftpDelete> for SftpDeleteHandler {
    fn handle(&self, command: SftpDelete) -> Result<(), ApplicationError> {
        validate_remote_path(&command.path).map_err(transfer_error)?;
        let host = load_host(self.hosts.as_ref(), command.host_id)?;
        self.transfer.delete(&host, &command.path, command.is_dir).map_err(transfer_error)
    }
}

// ---------------------------------------------------------------------------
// TCP port forwarding (ARK-110)
// ---------------------------------------------------------------------------

/// Maps an adapter forward failure into the command error surface.
fn forward_error(error: ForwardError) -> ApplicationError {
    ApplicationError::InvalidInput(error.to_string())
}

/// Starts a local or remote TCP forward over a saved host's shared transport.
#[derive(Debug, Clone)]
pub struct ForwardStart {
    pub host_id: HostId,
    pub rule: ForwardRule,
}

impl Command for ForwardStart {
    type Output = ForwardHandle;
}

pub struct ForwardStartHandler {
    hosts: Arc<dyn HostRepository>,
    forwarder: Arc<dyn PortForwarder>,
}

impl ForwardStartHandler {
    pub fn new(hosts: Arc<dyn HostRepository>, forwarder: Arc<dyn PortForwarder>) -> Self {
        Self { hosts, forwarder }
    }
}

impl CommandHandler<ForwardStart> for ForwardStartHandler {
    fn handle(&self, command: ForwardStart) -> Result<ForwardHandle, ApplicationError> {
        validate_forward_rule(&command.rule).map_err(forward_error)?;
        let host = load_host(self.hosts.as_ref(), command.host_id)?;
        self.forwarder.start(&host, command.rule).map_err(forward_error)
    }
}

/// Stops a forward previously returned by [`ForwardStart`].
#[derive(Debug, Clone, Copy)]
pub struct ForwardStop {
    pub handle: ForwardHandle,
}

impl Command for ForwardStop {
    type Output = ();
}

pub struct ForwardStopHandler {
    forwarder: Arc<dyn PortForwarder>,
}

impl ForwardStopHandler {
    pub fn new(forwarder: Arc<dyn PortForwarder>) -> Self {
        Self { forwarder }
    }
}

impl CommandHandler<ForwardStop> for ForwardStopHandler {
    fn handle(&self, command: ForwardStop) -> Result<(), ApplicationError> {
        self.forwarder.stop(command.handle).map_err(forward_error)
    }
}

/// Lists every forward currently owned by the adapter.
#[derive(Debug, Clone, Copy, Default)]
pub struct ForwardList;

impl Command for ForwardList {
    type Output = Vec<ActiveForward>;
}

pub struct ForwardListHandler {
    forwarder: Arc<dyn PortForwarder>,
}

impl ForwardListHandler {
    pub fn new(forwarder: Arc<dyn PortForwarder>) -> Self {
        Self { forwarder }
    }
}

impl CommandHandler<ForwardList> for ForwardListHandler {
    fn handle(&self, _command: ForwardList) -> Result<Vec<ActiveForward>, ApplicationError> {
        Ok(self.forwarder.list())
    }
}

// ---------------------------------------------------------------------------
// Small shared helper used by the UI
// ---------------------------------------------------------------------------

#[must_use]
pub fn host_view(host: &Host, has_password: bool) -> HostView {
    HostView::from_host(host, has_password)
}

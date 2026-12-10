use std::{
    collections::HashMap,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver},
        Arc, Mutex,
    },
};

use arka_application::{
    ActiveForward, Application, Clock, CollectMetrics, ConnectHost, CreateHost, CreateProfile,
    CreateSnippet, DeleteHost, DeleteProfile, DeleteSnippet, Dependencies, DuplicateHost,
    ExportVault, FileTransfer, FileTransferError, ForwardError, ForwardHandle, ForwardId,
    ForwardList, ForwardRule, ForwardStart, ForwardStop, GetHost, GetKnownHostKeys, GetProfile,
    GetSession, GitBranch, GitBranches, GitCheckout, GitCommit, GitDiff, GitFileChange,
    GitOperations, GitOpsError, GitStage, GitStatus, GitSubmodule, GitSubmoduleUpdate, GitSubmodules,
    GitUnstage, GitWorktree, GitWorktreeAdd, GitWorktreeRemove, GitWorktrees, HostRepository,
    IdGenerator, ImportReport, ImportSshConfig, ImportVault, ImportedHost, InspectRemoteWorkspace,
    KnownHostKeyView, KnownHostsError, KnownHostsInspector, ListHosts, ListProfiles, ListSnippets,
    MetricsProbe, MetricsTarget, OpenLocalTerminal, PortForwarder, ProbeError, ProfileRepository,
    QuickConnect, RemoteAuth, RemoteEntry, RemoteWorkspaceInspector, RepositoryError, SaveProfile,
    SecretError, SecretStore, SessionRepository, SetActiveProfile, SetFavoriteHost, SftpDelete,
    SftpList, SftpMkdir, SftpRead, SftpRename, SftpWrite, SnippetRepository, SshConfigError,
    SshConfigImporter, TerminalBackend, TerminalError, TerminalEvent, TerminalSpec, UpdateHost,
    UpdateProfileAvatar, UpdateSnippet, VaultDocument, VaultError, VaultHost, VaultProfile,
    VaultSnippet, VaultStore, WorkspaceError, WorkspaceInspector,
};
use arka_domain::{
    AuthMethod, GitContext, Host, HostId, Profile, ProfileId, ServerMetrics, Session, SessionId,
    Snippet, SnippetId, WorkspaceContext,
};
use chrono::{DateTime, Utc};

// ---------------------------------------------------------------------------
// Fakes (test doubles for every port)
// ---------------------------------------------------------------------------

struct MemoryHosts(Mutex<HashMap<HostId, Host>>);

impl HostRepository for MemoryHosts {
    fn save(&self, host: &Host) -> Result<(), RepositoryError> {
        self.0.lock().unwrap().insert(host.id(), host.clone());
        Ok(())
    }

    fn find_by_id(&self, id: HostId) -> Result<Option<Host>, RepositoryError> {
        Ok(self.0.lock().unwrap().get(&id).cloned())
    }

    fn list(&self) -> Result<Vec<Host>, RepositoryError> {
        let mut hosts: Vec<_> = self.0.lock().unwrap().values().cloned().collect();
        hosts.sort_by(|a, b| a.name().cmp(b.name()));
        Ok(hosts)
    }

    fn delete(&self, id: HostId) -> Result<(), RepositoryError> {
        self.0.lock().unwrap().remove(&id);
        Ok(())
    }
}

/// Several profiles with an in-memory active selection (ARK-405).
#[derive(Default)]
struct MemoryProfiles {
    profiles: Mutex<Vec<Profile>>,
    active: Mutex<Option<ProfileId>>,
}

impl ProfileRepository for MemoryProfiles {
    fn save(&self, profile: &Profile) -> Result<(), RepositoryError> {
        let mut profiles = self.profiles.lock().unwrap();
        match profiles.iter_mut().find(|saved| saved.id() == profile.id()) {
            Some(saved) => *saved = profile.clone(),
            None => profiles.push(profile.clone()),
        }
        Ok(())
    }

    fn find(&self) -> Result<Option<Profile>, RepositoryError> {
        let active = *self.active.lock().unwrap();
        let profiles = self.profiles.lock().unwrap();
        Ok(active
            .and_then(|id| profiles.iter().find(|profile| profile.id() == id).cloned())
            .or_else(|| profiles.first().cloned()))
    }

    fn list(&self) -> Result<Vec<Profile>, RepositoryError> {
        Ok(self.profiles.lock().unwrap().clone())
    }

    fn delete(&self, id: ProfileId) -> Result<(), RepositoryError> {
        self.profiles.lock().unwrap().retain(|profile| profile.id() != id);
        let mut active = self.active.lock().unwrap();
        if *active == Some(id) {
            *active = None;
        }
        Ok(())
    }

    fn set_active(&self, id: Option<ProfileId>) -> Result<(), RepositoryError> {
        *self.active.lock().unwrap() = id;
        Ok(())
    }
}

struct MemorySessions(Mutex<HashMap<SessionId, Session>>);

impl SessionRepository for MemorySessions {
    fn save(&self, session: &Session) -> Result<(), RepositoryError> {
        self.0.lock().unwrap().insert(session.id(), session.clone());
        Ok(())
    }

    fn find(&self, id: SessionId) -> Result<Option<Session>, RepositoryError> {
        Ok(self.0.lock().unwrap().get(&id).cloned())
    }

    fn list(&self) -> Result<Vec<Session>, RepositoryError> {
        Ok(self.0.lock().unwrap().values().cloned().collect())
    }

    fn remove(&self, id: SessionId) -> Result<(), RepositoryError> {
        self.0.lock().unwrap().remove(&id);
        Ok(())
    }
}

struct MemorySecrets(Mutex<HashMap<HostId, String>>);

struct MemorySnippets(Mutex<HashMap<SnippetId, Snippet>>);

impl SnippetRepository for MemorySnippets {
    fn save(&self, snippet: &Snippet) -> Result<(), RepositoryError> {
        self.0.lock().unwrap().insert(snippet.id(), snippet.clone());
        Ok(())
    }

    fn find_by_id(&self, id: SnippetId) -> Result<Option<Snippet>, RepositoryError> {
        Ok(self.0.lock().unwrap().get(&id).cloned())
    }

    fn list(&self) -> Result<Vec<Snippet>, RepositoryError> {
        let mut snippets: Vec<_> = self.0.lock().unwrap().values().cloned().collect();
        snippets.sort_by(|a, b| a.name().cmp(b.name()));
        Ok(snippets)
    }

    fn delete(&self, id: SnippetId) -> Result<(), RepositoryError> {
        self.0.lock().unwrap().remove(&id);
        Ok(())
    }
}

/// In-memory vault file used by the export/import tests. It keeps the last
/// document written, exactly as the JSON adapter would persist it.
#[derive(Default)]
struct MemoryVault(Mutex<Option<VaultDocument>>);

impl MemoryVault {
    fn document(&self) -> Option<VaultDocument> {
        self.0.lock().unwrap().clone()
    }
}

impl VaultStore for MemoryVault {
    fn write(&self, document: &VaultDocument) -> Result<(), VaultError> {
        *self.0.lock().unwrap() = Some(document.clone());
        Ok(())
    }

    fn read(&self) -> Result<VaultDocument, VaultError> {
        self.0
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| VaultError::new("no hay ningún vault exportado"))
    }

    fn location(&self) -> String {
        "memoria".to_owned()
    }
}

impl SecretStore for MemorySecrets {
    fn set_password(&self, host: HostId, password: &str) -> Result<(), SecretError> {
        self.0.lock().unwrap().insert(host, password.to_owned());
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

struct FixedClock(DateTime<Utc>);

impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        self.0
    }
}

struct SequentialIds(AtomicU64);

impl SequentialIds {
    fn next(&self) -> u128 {
        u128::from(self.0.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

impl IdGenerator for SequentialIds {
    fn host_id(&self) -> HostId {
        HostId::from_uuid(uuid::Uuid::from_u128(self.next()))
    }

    fn session_id(&self) -> SessionId {
        SessionId::from_uuid(uuid::Uuid::from_u128(self.next()))
    }

    fn profile_id(&self) -> ProfileId {
        ProfileId::from_uuid(uuid::Uuid::from_u128(self.next()))
    }
}

#[derive(Default)]
struct FakeTerminal {
    opened: Mutex<Vec<(SessionId, TerminalSpec)>>,
    writes: Mutex<Vec<(SessionId, Vec<u8>)>>,
    resizes: Mutex<Vec<(SessionId, u16, u16)>>,
    closed: Mutex<Vec<SessionId>>,
}

impl TerminalBackend for FakeTerminal {
    fn open(
        &self,
        session_id: SessionId,
        spec: TerminalSpec,
    ) -> Result<Receiver<TerminalEvent>, TerminalError> {
        self.opened.lock().unwrap().push((session_id, spec));
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(TerminalEvent::Connected);
        Ok(rx)
    }

    fn write(&self, session_id: SessionId, data: &[u8]) -> Result<(), TerminalError> {
        self.writes.lock().unwrap().push((session_id, data.to_vec()));
        Ok(())
    }

    fn resize(&self, session_id: SessionId, cols: u16, rows: u16) -> Result<(), TerminalError> {
        self.resizes.lock().unwrap().push((session_id, cols, rows));
        Ok(())
    }

    fn close(&self, session_id: SessionId) -> Result<(), TerminalError> {
        self.closed.lock().unwrap().push(session_id);
        Ok(())
    }
}

struct FakeProbe;

impl MetricsProbe for FakeProbe {
    fn probe(&self, _target: &MetricsTarget) -> Result<ServerMetrics, ProbeError> {
        ServerMetrics::new(12.5, 1_000, 2_000, Some([0.1, 0.2, 0.3]), Some(3_600), 18.0, Utc::now())
            .map_err(|error| ProbeError::new(error.to_string()))
    }
}

struct FakeInspector;

impl WorkspaceInspector for FakeInspector {
    fn inspect(&self, path: &Path) -> Result<WorkspaceContext, WorkspaceError> {
        Ok(WorkspaceContext::new(
            path.display().to_string(),
            Some(GitContext::new(
                path.display().to_string(),
                "main",
                Some("abc1234".into()),
                true,
                1,
                0,
            )),
        ))
    }
}

#[derive(Default)]
struct FakeRemoteInspector {
    calls: Mutex<Vec<(HostId, String)>>,
    failure: Mutex<Option<WorkspaceError>>,
}

impl FakeRemoteInspector {
    fn calls(&self) -> Vec<(HostId, String)> {
        self.calls.lock().unwrap().clone()
    }

    fn fail_with(&self, error: WorkspaceError) {
        *self.failure.lock().unwrap() = Some(error);
    }
}

impl RemoteWorkspaceInspector for FakeRemoteInspector {
    fn inspect(&self, host: &Host, path: &str) -> Result<WorkspaceContext, WorkspaceError> {
        self.calls.lock().unwrap().push((host.id(), path.to_owned()));
        if let Some(error) = self.failure.lock().unwrap().clone() {
            return Err(error);
        }
        Ok(WorkspaceContext::new(
            path,
            Some(GitContext::new(path, "main", Some("abc1234".into()), false, 0, 0)),
        ))
    }
}

/// In-memory `~/.ssh/config` importer. Tests seed it with parsed hosts.
#[derive(Default)]
struct FakeSshConfig {
    hosts: Mutex<Vec<ImportedHost>>,
    error: Mutex<Option<SshConfigError>>,
}

impl FakeSshConfig {
    fn set_hosts(&self, hosts: Vec<ImportedHost>) {
        *self.hosts.lock().unwrap() = hosts;
    }

    fn fail_with(&self, error: SshConfigError) {
        *self.error.lock().unwrap() = Some(error);
    }
}

impl SshConfigImporter for FakeSshConfig {
    fn load(&self, _path: Option<&Path>) -> Result<Vec<ImportedHost>, SshConfigError> {
        if let Some(error) = self.error.lock().unwrap().clone() {
            return Err(error);
        }
        Ok(self.hosts.lock().unwrap().clone())
    }
}

/// In-memory `known_hosts` inspector. Tests seed it with the keys a real
/// adapter would read from disk and record which hosts were inspected.
#[derive(Default)]
struct FakeKnownHosts {
    keys: Mutex<Vec<KnownHostKeyView>>,
    inspected: Mutex<Vec<HostId>>,
    error: Mutex<Option<KnownHostsError>>,
}

impl FakeKnownHosts {
    fn set_keys(&self, keys: Vec<KnownHostKeyView>) {
        *self.keys.lock().unwrap() = keys;
    }

    fn calls(&self) -> Vec<HostId> {
        self.inspected.lock().unwrap().clone()
    }

    fn fail_with(&self, error: KnownHostsError) {
        *self.error.lock().unwrap() = Some(error);
    }
}

impl KnownHostsInspector for FakeKnownHosts {
    fn inspect(&self, host: &Host) -> Result<Vec<KnownHostKeyView>, KnownHostsError> {
        self.inspected.lock().unwrap().push(host.id());
        if let Some(error) = self.error.lock().unwrap().clone() {
            return Err(error);
        }
        Ok(self.keys.lock().unwrap().clone())
    }
}

/// Recorded `add_worktree` call: root, path, optional branch, create flag.
type WorktreeAdd = (String, String, Option<String>, bool);

/// In-memory git adapter. It records every call so the tests can assert the
/// command layer forwards `root`, `file`, `staged` and the message unchanged.
#[derive(Default)]
struct FakeGitOps {
    files: Mutex<Vec<GitFileChange>>,
    branches: Mutex<Vec<GitBranch>>,
    checkouts: Mutex<Vec<(String, String, bool)>>,
    worktrees: Mutex<Vec<GitWorktree>>,
    worktree_adds: Mutex<Vec<WorktreeAdd>>,
    worktree_removals: Mutex<Vec<(String, String, bool)>>,
    submodules: Mutex<Vec<GitSubmodule>>,
    submodule_updates: Mutex<Vec<(String, bool, bool)>>,
    diff: Mutex<String>,
    diffs: Mutex<Vec<(String, String, bool)>>,
    staged: Mutex<Vec<(String, String)>>,
    unstaged: Mutex<Vec<(String, String)>>,
    commits: Mutex<Vec<(String, String)>>,
    failure: Mutex<Option<GitOpsError>>,
}

impl FakeGitOps {
    fn set_files(&self, files: Vec<GitFileChange>) {
        *self.files.lock().unwrap() = files;
    }

    fn set_branches(&self, branches: Vec<GitBranch>) {
        *self.branches.lock().unwrap() = branches;
    }

    fn set_worktrees(&self, worktrees: Vec<GitWorktree>) {
        *self.worktrees.lock().unwrap() = worktrees;
    }

    fn set_submodules(&self, submodules: Vec<GitSubmodule>) {
        *self.submodules.lock().unwrap() = submodules;
    }

    fn set_diff(&self, diff: &str) {
        *self.diff.lock().unwrap() = diff.to_owned();
    }

    fn fail_with(&self, error: GitOpsError) {
        *self.failure.lock().unwrap() = Some(error);
    }

    fn fail_if_configured(&self) -> Result<(), GitOpsError> {
        match self.failure.lock().unwrap().clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl GitOperations for FakeGitOps {
    fn status(&self, root: &str) -> Result<Vec<GitFileChange>, GitOpsError> {
        self.fail_if_configured()?;
        assert!(!root.is_empty(), "el comando debe llevar el root del repo");
        Ok(self.files.lock().unwrap().clone())
    }

    fn diff(&self, root: &str, file: &str, staged: bool) -> Result<String, GitOpsError> {
        self.fail_if_configured()?;
        assert!(!root.is_empty(), "el comando debe llevar el root del repo");
        assert!(!file.is_empty(), "el comando debe llevar la ruta del archivo");
        self.diffs.lock().unwrap().push((root.to_owned(), file.to_owned(), staged));
        Ok(self.diff.lock().unwrap().clone())
    }

    fn stage(&self, root: &str, file: &str) -> Result<(), GitOpsError> {
        self.fail_if_configured()?;
        self.staged.lock().unwrap().push((root.to_owned(), file.to_owned()));
        Ok(())
    }

    fn unstage(&self, root: &str, file: &str) -> Result<(), GitOpsError> {
        self.fail_if_configured()?;
        self.unstaged.lock().unwrap().push((root.to_owned(), file.to_owned()));
        Ok(())
    }

    fn commit(&self, root: &str, message: &str) -> Result<String, GitOpsError> {
        self.fail_if_configured()?;
        if message.trim().is_empty() {
            return Err(GitOpsError::new("el mensaje de commit no puede estar vacío"));
        }
        self.commits.lock().unwrap().push((root.to_owned(), message.to_owned()));
        Ok("abc1234".to_owned())
    }

    fn branches(&self, root: &str) -> Result<Vec<GitBranch>, GitOpsError> {
        self.fail_if_configured()?;
        assert!(!root.is_empty(), "el comando debe llevar el root del repo");
        Ok(self.branches.lock().unwrap().clone())
    }

    fn checkout(&self, root: &str, branch: &str, create: bool) -> Result<(), GitOpsError> {
        self.fail_if_configured()?;
        self.checkouts.lock().unwrap().push((root.to_owned(), branch.to_owned(), create));
        Ok(())
    }

    fn worktrees(&self, root: &str) -> Result<Vec<GitWorktree>, GitOpsError> {
        self.fail_if_configured()?;
        assert!(!root.is_empty(), "el comando debe llevar el root del repo");
        Ok(self.worktrees.lock().unwrap().clone())
    }

    fn add_worktree(
        &self,
        root: &str,
        path: &str,
        branch: Option<&str>,
        create_branch: bool,
    ) -> Result<(), GitOpsError> {
        self.fail_if_configured()?;
        self.worktree_adds.lock().unwrap().push((
            root.to_owned(),
            path.to_owned(),
            branch.map(str::to_owned),
            create_branch,
        ));
        Ok(())
    }

    fn remove_worktree(&self, root: &str, path: &str, force: bool) -> Result<(), GitOpsError> {
        self.fail_if_configured()?;
        self.worktree_removals.lock().unwrap().push((root.to_owned(), path.to_owned(), force));
        Ok(())
    }

    fn submodules(&self, root: &str) -> Result<Vec<GitSubmodule>, GitOpsError> {
        self.fail_if_configured()?;
        assert!(!root.is_empty(), "el comando debe llevar el root del repo");
        Ok(self.submodules.lock().unwrap().clone())
    }

    fn update_submodules(
        &self,
        root: &str,
        init: bool,
        recursive: bool,
    ) -> Result<(), GitOpsError> {
        self.fail_if_configured()?;
        self.submodule_updates.lock().unwrap().push((root.to_owned(), init, recursive));
        Ok(())
    }
}

/// In-memory SFTP adapter: records every call so the tests can assert the
/// command layer forwards the host, path and payload unchanged.
#[derive(Default)]
struct FakeFileTransfer {
    entries: Mutex<Vec<RemoteEntry>>,
    reads: Mutex<Vec<(HostId, String, u64)>>,
    writes: Mutex<Vec<(HostId, String, Vec<u8>)>>,
    mkdirs: Mutex<Vec<(HostId, String)>>,
    renames: Mutex<Vec<(HostId, String, String)>>,
    deletes: Mutex<Vec<(HostId, String, bool)>>,
    failure: Mutex<Option<FileTransferError>>,
    content: Mutex<Vec<u8>>,
}

impl FakeFileTransfer {
    fn set_entries(&self, entries: Vec<RemoteEntry>) {
        *self.entries.lock().unwrap() = entries;
    }

    fn set_content(&self, content: &[u8]) {
        *self.content.lock().unwrap() = content.to_vec();
    }

    fn fail_with(&self, error: FileTransferError) {
        *self.failure.lock().unwrap() = Some(error);
    }

    fn fail_if_configured(&self) -> Result<(), FileTransferError> {
        match self.failure.lock().unwrap().clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl FileTransfer for FakeFileTransfer {
    fn list(&self, _host: &Host, path: &str) -> Result<Vec<RemoteEntry>, FileTransferError> {
        self.fail_if_configured()?;
        assert!(!path.is_empty(), "el comando debe llevar la ruta remota");
        Ok(self.entries.lock().unwrap().clone())
    }

    fn read(&self, host: &Host, path: &str, max_bytes: u64) -> Result<Vec<u8>, FileTransferError> {
        self.fail_if_configured()?;
        self.reads.lock().unwrap().push((host.id(), path.to_owned(), max_bytes));
        Ok(self.content.lock().unwrap().clone())
    }

    fn write(&self, host: &Host, path: &str, data: &[u8]) -> Result<(), FileTransferError> {
        self.fail_if_configured()?;
        self.writes.lock().unwrap().push((host.id(), path.to_owned(), data.to_vec()));
        Ok(())
    }

    fn mkdir(&self, host: &Host, path: &str) -> Result<(), FileTransferError> {
        self.fail_if_configured()?;
        self.mkdirs.lock().unwrap().push((host.id(), path.to_owned()));
        Ok(())
    }

    fn rename(&self, host: &Host, from: &str, to: &str) -> Result<(), FileTransferError> {
        self.fail_if_configured()?;
        self.renames.lock().unwrap().push((host.id(), from.to_owned(), to.to_owned()));
        Ok(())
    }

    fn delete(&self, host: &Host, path: &str, is_dir: bool) -> Result<(), FileTransferError> {
        self.fail_if_configured()?;
        self.deletes.lock().unwrap().push((host.id(), path.to_owned(), is_dir));
        Ok(())
    }
}

/// In-memory forward registry: assigns sequential ids and records the host and
/// rule, so the command layer can be asserted without touching the network.
#[derive(Default)]
struct FakePortForwarder {
    active: Mutex<Vec<ActiveForward>>,
    next_id: AtomicU64,
    failure: Mutex<Option<ForwardError>>,
}

impl FakePortForwarder {
    fn fail_with(&self, error: ForwardError) {
        *self.failure.lock().unwrap() = Some(error);
    }

    fn fail_if_configured(&self) -> Result<(), ForwardError> {
        match self.failure.lock().unwrap().clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn active(&self) -> Vec<ActiveForward> {
        self.active.lock().unwrap().clone()
    }
}

impl PortForwarder for FakePortForwarder {
    fn start(&self, host: &Host, rule: ForwardRule) -> Result<ForwardHandle, ForwardError> {
        self.fail_if_configured()?;
        let id = ForwardId::new(self.next_id.fetch_add(1, Ordering::Relaxed).saturating_add(1));
        let handle = ForwardHandle::new(id);
        self.active.lock().unwrap().push(ActiveForward { handle, host_id: host.id(), rule });
        Ok(handle)
    }

    fn stop(&self, handle: ForwardHandle) -> Result<(), ForwardError> {
        self.fail_if_configured()?;
        let mut active = self.active.lock().unwrap();
        let before = active.len();
        active.retain(|forward| forward.handle != handle);
        if active.len() == before {
            return Err(ForwardError::NotFound(handle.id));
        }
        Ok(())
    }

    fn list(&self) -> Vec<ActiveForward> {
        self.active()
    }
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

struct Fixture {
    app: Application,
    hosts: Arc<MemoryHosts>,
    profiles: Arc<MemoryProfiles>,
    secrets: Arc<MemorySecrets>,
    snippets: Arc<MemorySnippets>,
    terminal: Arc<FakeTerminal>,
    remote: Arc<FakeRemoteInspector>,
    ssh_config: Arc<FakeSshConfig>,
    known_hosts: Arc<FakeKnownHosts>,
    vault: Arc<MemoryVault>,
    git_ops: Arc<FakeGitOps>,
    file_transfer: Arc<FakeFileTransfer>,
    port_forwarder: Arc<FakePortForwarder>,
}

fn fixture() -> Fixture {
    fixture_with_vault(Arc::new(MemoryVault::default()))
}

fn fixture_with_vault(vault: Arc<MemoryVault>) -> Fixture {
    let hosts = Arc::new(MemoryHosts(Mutex::new(HashMap::new())));
    let profiles = Arc::new(MemoryProfiles::default());
    let sessions = Arc::new(MemorySessions(Mutex::new(HashMap::new())));
    let secrets = Arc::new(MemorySecrets(Mutex::new(HashMap::new())));
    let snippets = Arc::new(MemorySnippets(Mutex::new(HashMap::new())));
    let terminal = Arc::new(FakeTerminal::default());
    let remote = Arc::new(FakeRemoteInspector::default());
    let ssh_config = Arc::new(FakeSshConfig::default());
    let known_hosts = Arc::new(FakeKnownHosts::default());
    let git_ops = Arc::new(FakeGitOps::default());
    let file_transfer = Arc::new(FakeFileTransfer::default());
    let port_forwarder = Arc::new(FakePortForwarder::default());
    let clock = Arc::new(FixedClock(DateTime::from_timestamp(1_700_000_000, 0).unwrap()));
    let ids = Arc::new(SequentialIds(AtomicU64::new(0)));

    let app = Application::new(Dependencies {
        hosts: hosts.clone(),
        profiles: profiles.clone(),
        sessions,
        snippets: snippets.clone(),
        secrets: secrets.clone(),
        clock,
        ids,
        terminal: terminal.clone(),
        metrics: Arc::new(FakeProbe),
        inspector: Arc::new(FakeInspector),
        remote_inspector: remote.clone(),
        ssh_config: ssh_config.clone(),
        known_hosts: known_hosts.clone(),
        vault: vault.clone(),
        git_ops: git_ops.clone(),
        file_transfer: file_transfer.clone(),
        port_forwarder: port_forwarder.clone(),
    });

    Fixture {
        app,
        hosts,
        profiles,
        secrets,
        snippets,
        terminal,
        remote,
        ssh_config,
        known_hosts,
        vault,
        git_ops,
        file_transfer,
        port_forwarder,
    }
}

fn create_host_command(hostname: &str) -> CreateHost {
    CreateHost {
        name: "Producción".into(),
        hostname: hostname.into(),
        port: Some(2222),
        username: "deploy".into(),
        auth: AuthMethod::Password,
        tags: vec!["prod".into(), "web".into()],
        group: Some("AWS".into()),
        jump_host_id: None,
        shell_enabled: true,
        alert_thresholds: arka_domain::AlertThresholds::default(),
        password: Some("s3cret".into()),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn create_host_persists_host_and_secret() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();

    let host = fixture.hosts.find_by_id(id).unwrap().unwrap();
    assert_eq!(host.hostname(), "prod.example.com");
    assert_eq!(host.port(), 2222);
    assert_eq!(host.tags().collect::<Vec<_>>(), vec!["prod", "web"]);
    assert_eq!(fixture.secrets.get_password(id).unwrap().as_deref(), Some("s3cret"));

    let view = fixture.app.query(GetHost { id }).unwrap().unwrap();
    assert_eq!(view.id, id.to_string());
    assert_eq!(view.auth_label(), "contraseña");
    assert!(view.has_password);
    assert_eq!(view.endpoint(), "deploy@prod.example.com:2222");
}

#[test]
fn create_host_persists_the_jump_host() {
    let fixture = fixture();
    let bastion = fixture.app.dispatch(create_host_command("bastion.example.com")).unwrap();

    let mut command = create_host_command("internal.example.com");
    command.jump_host_id = Some(bastion);
    let target = fixture.app.dispatch(command).unwrap();

    let host = fixture.hosts.find_by_id(target).unwrap().unwrap();
    assert_eq!(host.jump_host_id(), Some(bastion));
}

#[test]
fn create_password_host_without_password_fails() {
    let fixture = fixture();
    let mut command = create_host_command("prod.example.com");
    command.password = None;
    let error = fixture.app.dispatch(command).unwrap_err();
    assert!(matches!(error, arka_application::ApplicationError::PasswordRequired));
    assert!(fixture.apps_hosts_empty());
}

#[test]
fn list_hosts_sorts_and_reports_secret_presence() {
    let fixture = fixture();
    let mut second = create_host_command("z.example.com");
    second.name = "Zeta".into();
    second.auth = AuthMethod::Agent;
    second.password = None;
    fixture.app.dispatch(create_host_command("a.example.com")).unwrap();
    fixture.app.dispatch(second).unwrap();

    let hosts = fixture.app.query(ListHosts).unwrap();
    assert_eq!(hosts.len(), 2);
    assert_eq!(hosts[0].name, "Producción");
    assert_eq!(hosts[1].name, "Zeta");
    assert!(hosts[0].has_password);
    assert!(!hosts[1].has_password);
}

#[test]
fn connect_host_resolves_password_and_tracks_session() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();

    let opened = fixture.app.dispatch(ConnectHost { host_id: id, cols: 120, rows: 40 }).unwrap();

    let opened_specs = fixture.terminal.opened.lock().unwrap();
    let (session_id, spec) = &opened_specs[0];
    assert_eq!(*session_id, opened.session_id);
    match spec {
        TerminalSpec::Remote { hostname, port, username, auth, cols, rows, .. } => {
            assert_eq!(hostname, "prod.example.com");
            assert_eq!(*port, 2222);
            assert_eq!(username, "deploy");
            assert_eq!(auth, &RemoteAuth::Password("s3cret".to_string().into()));
            assert_eq!((*cols, *rows), (120, 40));
        }
        other => panic!("expected remote spec, got {other:?}"),
    }

    let session = fixture.app.query(GetSession { id: opened.session_id }).unwrap().unwrap();
    assert_eq!(session.status, "connecting");
    assert!(!session.is_local);
}

#[test]
fn quick_connect_opens_an_ephemeral_remote_without_saving_a_host() {
    let fixture = fixture();

    let opened = fixture
        .app
        .dispatch(QuickConnect {
            name: String::new(),
            hostname: "quick.example.com".into(),
            port: 2222,
            username: "deploy".into(),
            auth: AuthMethod::Password,
            password: Some("s3cret".into()),
            cols: 100,
            rows: 30,
        })
        .unwrap();

    let opened_specs = fixture.terminal.opened.lock().unwrap();
    let (session_id, spec) = &opened_specs[0];
    assert_eq!(*session_id, opened.session_id);
    match spec {
        TerminalSpec::Remote { host_id, hostname, port, username, auth, cols, rows } => {
            assert_eq!(hostname, "quick.example.com");
            assert_eq!(*port, 2222);
            assert_eq!(username, "deploy");
            assert_eq!(auth, &RemoteAuth::Password("s3cret".to_string().into()));
            assert_eq!((*cols, *rows), (100, 30));
            assert!(
                fixture.hosts.find_by_id(*host_id).unwrap().is_none(),
                "la conexión rápida no debe guardar el host efímero"
            );
            assert!(
                fixture.secrets.get_password(*host_id).unwrap().is_none(),
                "la contraseña no debe persistirse"
            );
        }
        other => panic!("expected remote spec, got {other:?}"),
    }
    assert!(fixture.hosts.list().unwrap().is_empty(), "el repositorio de hosts sigue intacto");

    let session = fixture.app.query(GetSession { id: opened.session_id }).unwrap().unwrap();
    assert_eq!(session.status, "connecting");
    assert!(!session.is_local);
}

#[test]
fn quick_connect_without_password_fails_before_opening_anything() {
    let fixture = fixture();

    let error = fixture
        .app
        .dispatch(QuickConnect {
            name: "Rápido".into(),
            hostname: "quick.example.com".into(),
            port: 22,
            username: "deploy".into(),
            auth: AuthMethod::Password,
            password: None,
            cols: 80,
            rows: 24,
        })
        .unwrap_err();

    assert!(matches!(error, arka_application::ApplicationError::PasswordRequired));
    assert!(fixture.hosts.list().unwrap().is_empty());
    assert!(fixture.terminal.opened.lock().unwrap().is_empty());
}

#[test]
fn quick_connect_with_agent_auth_does_not_need_a_password() {
    let fixture = fixture();

    fixture
        .app
        .dispatch(QuickConnect {
            name: String::new(),
            hostname: "quick.example.com".into(),
            port: 22,
            username: "deploy".into(),
            auth: AuthMethod::Agent,
            password: None,
            cols: 80,
            rows: 24,
        })
        .unwrap();

    let opened_specs = fixture.terminal.opened.lock().unwrap();
    match &opened_specs[0].1 {
        TerminalSpec::Remote { auth, .. } => assert_eq!(auth, &RemoteAuth::Agent),
        other => panic!("expected remote spec, got {other:?}"),
    }
}

#[test]
fn open_local_terminal_uses_local_spec() {
    let fixture = fixture();
    let opened = fixture
        .app
        .dispatch(OpenLocalTerminal { cols: 80, rows: 24, shell: Some("/bin/sh".into()) })
        .unwrap();

    let opened_specs = fixture.terminal.opened.lock().unwrap();
    match &opened_specs[0].1 {
        TerminalSpec::Local { shell, cols, rows, .. } => {
            assert_eq!(shell, "/bin/sh");
            assert_eq!((*cols, *rows), (80, 24));
        }
        other => panic!("expected local spec, got {other:?}"),
    }

    let session = fixture.app.query(GetSession { id: opened.session_id }).unwrap().unwrap();
    assert!(session.is_local);
    assert_eq!(session.target, "Local");
}

#[test]
fn update_host_rotates_secret_and_removes_it_when_switching_to_agent() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();

    fixture
        .app
        .dispatch(UpdateHost {
            id,
            name: "Staging".into(),
            hostname: "staging.example.com".into(),
            port: 22,
            username: "ops".into(),
            auth: AuthMethod::Password,
            tags: vec![],
            group: None,
            jump_host_id: None,
            shell_enabled: true,
            alert_thresholds: arka_domain::AlertThresholds::default(),
            password: Some("new-secret".into()),
        })
        .unwrap();
    assert_eq!(fixture.secrets.get_password(id).unwrap().as_deref(), Some("new-secret"));

    fixture
        .app
        .dispatch(UpdateHost {
            id,
            name: "Staging".into(),
            hostname: "staging.example.com".into(),
            port: 22,
            username: "ops".into(),
            auth: AuthMethod::Agent,
            tags: vec![],
            group: None,
            jump_host_id: None,
            shell_enabled: true,
            alert_thresholds: arka_domain::AlertThresholds::default(),
            password: None,
        })
        .unwrap();
    assert!(fixture.secrets.get_password(id).unwrap().is_none());

    let view = fixture.app.query(GetHost { id }).unwrap().unwrap();
    assert_eq!(view.name, "Staging");
    assert_eq!(view.auth_kind, "agent");
}

#[test]
fn duplicate_host_copies_secret_and_leaves_original_intact() {
    let fixture = fixture();
    let original_id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();
    let original = fixture.hosts.find_by_id(original_id).unwrap().unwrap();

    let copy_id = fixture
        .app
        .dispatch(DuplicateHost { id: original_id, name: "Producción (copia)".into() })
        .unwrap();

    assert_ne!(copy_id, original_id);
    let copy = fixture.hosts.find_by_id(copy_id).unwrap().unwrap();
    assert_eq!(copy.name(), "Producción (copia)");
    assert_eq!(copy.hostname(), original.hostname());
    assert_eq!(copy.port(), original.port());
    assert_eq!(copy.username(), original.username());
    assert_eq!(copy.tags().collect::<Vec<_>>(), original.tags().collect::<Vec<_>>());
    assert_eq!(copy.group(), original.group());
    assert_eq!(fixture.secrets.get_password(copy_id).unwrap().as_deref(), Some("s3cret"));

    // The original keeps its identity, data and secret.
    let still_original = fixture.hosts.find_by_id(original_id).unwrap().unwrap();
    assert_eq!(still_original, original);
    assert_eq!(fixture.secrets.get_password(original_id).unwrap().as_deref(), Some("s3cret"));
}

#[test]
fn create_host_rejects_duplicate_endpoint_without_overwriting() {
    let fixture = fixture();
    let original_id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();
    let original = fixture.hosts.find_by_id(original_id).unwrap().unwrap();

    let mut second = create_host_command("PROD.example.com");
    second.name = "Otra".into();
    let error = fixture.app.dispatch(second).unwrap_err();

    match error {
        arka_application::ApplicationError::DuplicateHost { hostname, port, username, .. } => {
            assert_eq!(hostname, "prod.example.com");
            assert_eq!(port, 2222);
            assert_eq!(username, "deploy");
        }
        other => panic!("expected DuplicateHost, got {other:?}"),
    }

    let hosts = fixture.hosts.list().unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0], original);
    assert_eq!(fixture.secrets.get_password(original_id).unwrap().as_deref(), Some("s3cret"));
}

#[test]
fn delete_host_removes_host_and_secret() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();
    fixture.app.dispatch(DeleteHost { id }).unwrap();
    assert!(fixture.hosts.find_by_id(id).unwrap().is_none());
    assert!(fixture.secrets.get_password(id).unwrap().is_none());
    assert!(fixture.app.query(GetHost { id }).unwrap().is_none());
}

#[test]
fn set_favorite_persists_and_is_visible_in_queries() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();
    assert!(!fixture.app.query(GetHost { id }).unwrap().unwrap().favorite);

    fixture.app.dispatch(SetFavoriteHost { id, favorite: true }).unwrap();

    assert!(fixture.hosts.find_by_id(id).unwrap().unwrap().is_favorite());
    assert!(fixture.app.query(GetHost { id }).unwrap().unwrap().favorite);
    assert!(fixture.app.query(ListHosts).unwrap()[0].favorite);

    fixture.app.dispatch(SetFavoriteHost { id, favorite: false }).unwrap();
    assert!(!fixture.app.query(GetHost { id }).unwrap().unwrap().favorite);
}

#[test]
fn set_favorite_on_unknown_host_returns_not_found() {
    let fixture = fixture();
    let error =
        fixture.app.dispatch(SetFavoriteHost { id: HostId::new(), favorite: true }).unwrap_err();
    assert!(matches!(error, arka_application::ApplicationError::HostNotFound(_)));
}

#[test]
fn write_resize_and_close_are_forwarded_to_terminal() {
    use arka_application::{CloseSession, ResizeSession, WriteToSession};

    let fixture = fixture();
    let opened =
        fixture.app.dispatch(OpenLocalTerminal { cols: 80, rows: 24, shell: None }).unwrap();

    fixture
        .app
        .dispatch(WriteToSession { session_id: opened.session_id, data: b"ls\n".to_vec() })
        .unwrap();
    fixture
        .app
        .dispatch(ResizeSession { session_id: opened.session_id, cols: 100, rows: 30 })
        .unwrap();
    fixture.app.dispatch(CloseSession { session_id: opened.session_id }).unwrap();

    assert_eq!(fixture.terminal.writes.lock().unwrap()[0].1, b"ls\n");
    assert_eq!(fixture.terminal.resizes.lock().unwrap()[0], (opened.session_id, 100, 30));
    assert_eq!(fixture.terminal.closed.lock().unwrap().as_slice(), &[opened.session_id]);
}

#[test]
fn first_run_profile_is_created_and_then_updated() {
    let fixture = fixture();
    assert!(fixture.app.query(GetProfile).unwrap().is_none());

    let id = fixture
        .app
        .dispatch(SaveProfile {
            name: "José Alba".into(),
            email: Some("jose@example.com".into()),
            accent_hex: Some("#2dd4bf".into()),
        })
        .unwrap();

    let profile = fixture.app.query(GetProfile).unwrap().unwrap();
    assert_eq!(profile.id, id.to_string());
    assert_eq!(profile.name, "José Alba");
    assert_eq!(profile.initials, "JA");
    assert!(profile.is_gravatar);
    assert!(profile.avatar_url.unwrap().contains("gravatar.com"));

    fixture
        .app
        .dispatch(SaveProfile {
            name: "José A.".into(),
            email: Some("jose@example.com".into()),
            accent_hex: Some("#f97316".into()),
        })
        .unwrap();
    let updated = fixture.app.query(GetProfile).unwrap().unwrap();
    assert_eq!(updated.name, "José A.");
    assert_eq!(updated.accent_hex, "#f97316");
    assert_eq!(fixture.profiles.find().unwrap().unwrap().id(), id);
}

#[test]
fn update_profile_avatar_persists_local_path_and_privacy() {
    let fixture = fixture();
    fixture
        .app
        .dispatch(SaveProfile {
            name: "José".into(),
            email: Some("jose@example.com".into()),
            accent_hex: Some("#2dd4bf".into()),
        })
        .unwrap();

    fixture
        .app
        .dispatch(UpdateProfileAvatar {
            local_path: Some("/home/jose/foto.png".into()),
            cache_path: Some("/data/avatars/perfil.png".into()),
            use_gravatar: false,
        })
        .unwrap();

    let profile = fixture.app.query(GetProfile).unwrap().unwrap();
    assert_eq!(profile.avatar_local.as_deref(), Some("/home/jose/foto.png"));
    assert_eq!(profile.avatar_cache.as_deref(), Some("/data/avatars/perfil.png"));
    assert_eq!(profile.avatar_file.as_deref(), Some("/data/avatars/perfil.png"));
    assert!(!profile.use_gravatar);
    assert!(profile.avatar_url.as_deref().unwrap_or_default().starts_with("file://"));
    assert!(!profile.is_gravatar);

    fixture
        .app
        .dispatch(UpdateProfileAvatar { local_path: None, cache_path: None, use_gravatar: true })
        .unwrap();
    let restored = fixture.app.query(GetProfile).unwrap().unwrap();
    assert!(restored.avatar_file.is_none());
    assert!(restored.use_gravatar);
    assert!(restored.avatar_url.unwrap().contains("gravatar.com"));
}

#[test]
fn update_profile_avatar_rejects_invalid_paths_and_missing_profile() {
    let fixture = fixture();
    let error = fixture
        .app
        .dispatch(UpdateProfileAvatar {
            local_path: Some("foto.png".into()),
            cache_path: None,
            use_gravatar: true,
        })
        .unwrap_err();
    assert!(matches!(error, arka_application::ApplicationError::InvalidInput(_)));

    fixture
        .app
        .dispatch(SaveProfile { name: "José".into(), email: None, accent_hex: None })
        .unwrap();
    let error = fixture
        .app
        .dispatch(UpdateProfileAvatar {
            local_path: Some("/home/jose/foto.bmp".into()),
            cache_path: None,
            use_gravatar: true,
        })
        .unwrap_err();
    assert!(matches!(error, arka_application::ApplicationError::Profile(_)));
    assert!(fixture.app.query(GetProfile).unwrap().unwrap().avatar_local.is_none());
}

#[test]
fn create_profile_adds_a_second_profile_and_selects_it() {
    let fixture = fixture();
    let first = fixture
        .app
        .dispatch(SaveProfile {
            name: "Personal".into(),
            email: Some("jose@example.com".into()),
            accent_hex: Some("#2dd4bf".into()),
        })
        .unwrap();

    let second = fixture
        .app
        .dispatch(CreateProfile {
            name: "Trabajo".into(),
            email: None,
            accent_hex: Some("#f97316".into()),
        })
        .unwrap();
    assert_ne!(first, second);

    let listed = fixture.app.query(ListProfiles).unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().any(|profile| profile.id == first.to_string()));
    assert!(listed.iter().any(|profile| profile.id == second.to_string()));

    let active = fixture.app.query(GetProfile).unwrap().unwrap();
    assert_eq!(active.id, second.to_string());
    assert_eq!(active.name, "Trabajo");
}

#[test]
fn set_active_profile_switches_the_visible_profile() {
    let fixture = fixture();
    let first = fixture
        .app
        .dispatch(SaveProfile { name: "Personal".into(), email: None, accent_hex: None })
        .unwrap();
    fixture
        .app
        .dispatch(CreateProfile { name: "Trabajo".into(), email: None, accent_hex: None })
        .unwrap();

    fixture.app.dispatch(SetActiveProfile { id: first }).unwrap();
    assert_eq!(fixture.app.query(GetProfile).unwrap().unwrap().id, first.to_string());

    let error = fixture
        .app
        .dispatch(SetActiveProfile { id: ProfileId::new() })
        .unwrap_err();
    assert!(matches!(error, arka_application::ApplicationError::InvalidInput(_)));
}

#[test]
fn delete_profile_removes_it_and_refuses_the_last_one() {
    let fixture = fixture();
    let first = fixture
        .app
        .dispatch(SaveProfile { name: "Personal".into(), email: None, accent_hex: None })
        .unwrap();
    let second = fixture
        .app
        .dispatch(CreateProfile { name: "Trabajo".into(), email: None, accent_hex: None })
        .unwrap();

    // Deleting the active profile falls back to the one that remains.
    fixture.app.dispatch(DeleteProfile { id: second }).unwrap();
    assert_eq!(fixture.app.query(ListProfiles).unwrap().len(), 1);
    assert_eq!(fixture.app.query(GetProfile).unwrap().unwrap().id, first.to_string());

    let error = fixture.app.dispatch(DeleteProfile { id: first }).unwrap_err();
    assert!(matches!(error, arka_application::ApplicationError::InvalidInput(_)));
    assert_eq!(fixture.app.query(ListProfiles).unwrap().len(), 1);

    let error = fixture.app.dispatch(DeleteProfile { id: ProfileId::new() }).unwrap_err();
    assert!(matches!(error, arka_application::ApplicationError::InvalidInput(_)));
}

#[test]
fn metrics_command_probes_locally_and_remotely() {
    let fixture = fixture();
    let local = fixture.app.dispatch(CollectMetrics { host_id: None }).unwrap();
    assert_eq!(local.cpu_percent(), 12.5);
    assert_eq!(local.latency_ms(), 18.0);

    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();
    let remote = fixture.app.dispatch(CollectMetrics { host_id: Some(id) }).unwrap();
    assert_eq!(remote.memory_total_bytes(), 2_000);
}

#[test]
fn workspace_command_reports_git_context() {
    use arka_application::InspectWorkspace;

    let fixture = fixture();
    let workspace = fixture
        .app
        .dispatch(InspectWorkspace { path: "/home/josalba/github/Arka-ssh".into() })
        .unwrap();
    assert!(workspace.is_repo());
    assert_eq!(workspace.git().unwrap().branch(), "main");
    assert_eq!(workspace.git().unwrap().summary(), "main* ↑1");
}

#[test]
fn inspect_remote_workspace_loads_host_and_delegates_with_the_path() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();

    let workspace = fixture
        .app
        .dispatch(InspectRemoteWorkspace { host_id: id, path: "/srv/app".into() })
        .unwrap();

    assert!(workspace.is_repo());
    assert_eq!(workspace.path(), "/srv/app");
    assert_eq!(workspace.git().unwrap().branch(), "main");
    assert_eq!(fixture.remote.calls(), vec![(id, "/srv/app".to_string())]);
}

#[test]
fn inspect_remote_workspace_on_unknown_host_returns_not_found() {
    let fixture = fixture();
    let unknown = HostId::new();

    let error = fixture
        .app
        .dispatch(InspectRemoteWorkspace { host_id: unknown, path: "/srv/app".into() })
        .unwrap_err();

    assert!(matches!(error, arka_application::ApplicationError::HostNotFound(id) if id == unknown));
    assert!(fixture.remote.calls().is_empty(), "no se delega sin host");
}

#[test]
fn inspect_remote_workspace_propagates_inspector_errors() {
    let fixture = fixture();
    fixture.remote.fail_with(WorkspaceError::new("el host no respondió a tiempo"));
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();

    let error = fixture
        .app
        .dispatch(InspectRemoteWorkspace { host_id: id, path: "/srv/app".into() })
        .unwrap_err();

    match error {
        arka_application::ApplicationError::Workspace(error) => {
            assert!(error.0.contains("no respondió"), "mensaje inesperado: {}", error.0);
        }
        other => panic!("expected Workspace error, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Known hosts inspection (ARK-108/ARK-201)
// ---------------------------------------------------------------------------

fn known_key(algorithm: &str, fingerprint: &str) -> KnownHostKeyView {
    KnownHostKeyView { algorithm: algorithm.into(), fingerprint: fingerprint.into() }
}

#[test]
fn get_known_host_keys_loads_host_and_delegates() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();
    let keys = vec![
        known_key("ssh-ed25519", "SHA256:first"),
        known_key("ecdsa-sha2-nistp256", "SHA256:second"),
    ];
    fixture.known_hosts.set_keys(keys.clone());

    let result = fixture.app.query(GetKnownHostKeys { host_id: id }).unwrap();

    assert_eq!(result, keys);
    assert_eq!(fixture.known_hosts.calls(), vec![id]);
}

#[test]
fn get_known_host_keys_on_unknown_host_returns_not_found_without_delegating() {
    let fixture = fixture();
    let unknown = HostId::new();

    let error = fixture.app.query(GetKnownHostKeys { host_id: unknown }).unwrap_err();

    assert!(matches!(error, arka_application::ApplicationError::HostNotFound(id) if id == unknown));
    assert!(fixture.known_hosts.calls().is_empty(), "no se consulta sin host");
}

#[test]
fn get_known_host_keys_accepts_an_empty_list() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();

    let keys = fixture.app.query(GetKnownHostKeys { host_id: id }).unwrap();

    assert!(keys.is_empty(), "un host sin entradas known_hosts devuelve lista vacía");
    assert_eq!(fixture.known_hosts.calls(), vec![id]);
}

#[test]
fn get_known_host_keys_surfaces_inspector_errors() {
    let fixture = fixture();
    fixture.known_hosts.fail_with(KnownHostsError::new("no se pudo leer el archivo"));
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();

    let error = fixture.app.query(GetKnownHostKeys { host_id: id }).unwrap_err();

    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("no se pudo leer"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// SSH config import (ARK-104)
// ---------------------------------------------------------------------------

fn imported(name: &str, hostname: &str, port: u16, username: &str) -> ImportedHost {
    ImportedHost {
        name: name.into(),
        hostname: hostname.into(),
        port,
        username: username.into(),
        auth: AuthMethod::Agent,
    }
}

#[test]
fn import_ssh_config_creates_tagged_hosts() {
    let fixture = fixture();
    fixture.ssh_config.set_hosts(vec![
        imported("prod", "prod.example.com", 22, "deploy"),
        ImportedHost {
            name: "bastion".into(),
            hostname: "bastion.example.com".into(),
            port: 2222,
            username: "ops".into(),
            auth: AuthMethod::PrivateKey { path: "~/.ssh/id_ed25519".into() },
        },
    ]);

    let report = fixture.app.dispatch(ImportSshConfig { path: None }).unwrap();
    assert_eq!(report, ImportReport { imported: 2, skipped: 0, errors: Vec::new() });

    let hosts = fixture.app.query(ListHosts).unwrap();
    assert_eq!(hosts.len(), 2);
    assert!(hosts.iter().all(|host| host.tags == vec!["ssh-config"]));
    assert!(hosts.iter().all(|host| host.group.is_none()));
    assert!(hosts.iter().all(|host| !host.has_password));

    let bastion = hosts.iter().find(|host| host.name == "bastion").unwrap();
    assert_eq!(bastion.hostname, "bastion.example.com");
    assert_eq!(bastion.port, 2222);
    assert_eq!(bastion.username, "ops");
    assert_eq!(bastion.auth_kind, "private_key");
    assert_eq!(bastion.key_path.as_deref(), Some("~/.ssh/id_ed25519"));
}

#[test]
fn import_ssh_config_skips_endpoints_already_saved() {
    let fixture = fixture();
    fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();

    // Same endpoint written with different case: the domain normalizes it.
    fixture.ssh_config.set_hosts(vec![
        imported("Producción repetida", "PROD.example.com", 2222, "deploy"),
        imported("staging", "staging.example.com", 22, "deploy"),
    ]);

    let report = fixture.app.dispatch(ImportSshConfig { path: None }).unwrap();
    assert_eq!(report.imported, 1);
    assert_eq!(report.skipped, 1);
    assert!(report.errors.is_empty());
    assert_eq!(fixture.app.query(ListHosts).unwrap().len(), 2);
}

#[test]
fn import_ssh_config_reports_invalid_hosts_and_keeps_going() {
    let fixture = fixture();
    fixture.ssh_config.set_hosts(vec![
        imported("malo", "bad host", 22, "deploy"),
        imported("bueno", "good.example.com", 22, "deploy"),
    ]);

    let report = fixture.app.dispatch(ImportSshConfig { path: None }).unwrap();
    assert_eq!(report.imported, 1);
    assert_eq!(report.skipped, 0);
    assert_eq!(report.errors.len(), 1);
    assert!(report.errors[0].contains("malo"), "mensaje inesperado: {}", report.errors[0]);

    let hosts = fixture.app.query(ListHosts).unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].name, "bueno");
}

#[test]
fn import_ssh_config_surfaces_load_errors() {
    let fixture = fixture();
    fixture
        .ssh_config
        .fail_with(SshConfigError::new("no se encontró el archivo de configuración SSH"));

    let error =
        fixture.app.dispatch(ImportSshConfig { path: Some("/no/existe".into()) }).unwrap_err();

    assert!(
        matches!(&error, arka_application::ApplicationError::InvalidInput(message) if message.contains("no se encontró")),
        "error inesperado: {error:?}"
    );
}

// ---------------------------------------------------------------------------
// Reusable command snippets (ARK-112)
// ---------------------------------------------------------------------------

fn create_snippet_command(name: &str, command: &str) -> CreateSnippet {
    CreateSnippet { name: name.into(), command: command.into(), tags: vec!["ops".into()] }
}

#[test]
fn snippet_crud_roundtrip_is_visible_through_the_query() {
    let fixture = fixture();
    let first = fixture
        .app
        .dispatch(create_snippet_command("  Desplegar api ", "kubectl rollout restart deploy/api"))
        .unwrap();
    let second = fixture
        .app
        .dispatch(create_snippet_command("Ver logs", "kubectl logs -f deploy/api"))
        .unwrap();

    assert_ne!(first, second);
    let saved = fixture.snippets.find_by_id(first).unwrap().unwrap();
    assert_eq!(saved.name(), "Desplegar api");
    assert_eq!(saved.command(), "kubectl rollout restart deploy/api");
    assert_eq!(saved.tags(), &["ops".to_owned()]);

    let views = fixture.app.query(ListSnippets).unwrap();
    assert_eq!(views.len(), 2);
    // The in-memory fake mirrors the adapter: sorted by name.
    assert_eq!(views[0].name, "Desplegar api");
    assert_eq!(views[1].name, "Ver logs");
    assert_eq!(views[0].id, first.to_string());
    assert_eq!(views[0].command, "kubectl rollout restart deploy/api");
    assert_eq!(views[0].tags, vec!["ops".to_owned()]);
    assert!(!views[0].updated_at.is_empty());

    fixture
        .app
        .dispatch(UpdateSnippet {
            id: first,
            name: "Desplegar api (prod)".into(),
            command: "kubectl rollout restart deploy/api -n prod".into(),
            tags: vec!["#ops".into(), "k8s".into()],
        })
        .unwrap();
    let updated = fixture.app.query(ListSnippets).unwrap();
    let updated = updated.iter().find(|view| view.id == first.to_string()).unwrap();
    assert_eq!(updated.name, "Desplegar api (prod)");
    assert_eq!(updated.command, "kubectl rollout restart deploy/api -n prod");
    assert_eq!(updated.tags, vec!["k8s".to_owned(), "ops".to_owned()]);

    fixture.app.dispatch(DeleteSnippet { id: first }).unwrap();
    assert!(fixture.snippets.find_by_id(first).unwrap().is_none());
    assert_eq!(fixture.app.query(ListSnippets).unwrap().len(), 1);
}

#[test]
fn create_snippet_propagates_domain_validation_errors() {
    let fixture = fixture();

    let error = fixture.app.dispatch(create_snippet_command("   ", "ls")).unwrap_err();
    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("nombre"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }

    let error = fixture.app.dispatch(create_snippet_command("Listar", "  \n ")).unwrap_err();
    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("comando"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }

    assert!(fixture.snippets.list().unwrap().is_empty(), "no se guarda un snippet inválido");
}

#[test]
fn update_snippet_on_unknown_id_fails_without_creating_it() {
    let fixture = fixture();
    let unknown = SnippetId::new();

    let error = fixture
        .app
        .dispatch(UpdateSnippet {
            id: unknown,
            name: "Nuevo".into(),
            command: "pwd".into(),
            tags: vec![],
        })
        .unwrap_err();

    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("no existe"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
    assert!(fixture.snippets.find_by_id(unknown).unwrap().is_none());
}

#[test]
fn list_snippets_is_empty_on_a_fresh_application() {
    let fixture = fixture();
    assert!(fixture.app.query(ListSnippets).unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Vault export/import (ARK-105/ARK-702)
// ---------------------------------------------------------------------------

fn vault_host(hostname: &str, name: &str) -> VaultHost {
    VaultHost {
        name: name.into(),
        hostname: hostname.into(),
        port: 22,
        username: "deploy".into(),
        auth: AuthMethod::Agent,
        tags: vec!["imported".into()],
        group: None,
        favorite: false,
    }
}

#[test]
fn vault_export_then_import_roundtrips_hosts_snippets_and_profile() {
    let first = fixture();
    let host_id = first.app.dispatch(create_host_command("prod.example.com")).unwrap();
    first.app.dispatch(SetFavoriteHost { id: host_id, favorite: true }).unwrap();
    first
        .app
        .dispatch(create_snippet_command("Desplegar api", "kubectl rollout restart deploy/api"))
        .unwrap();
    first
        .app
        .dispatch(SaveProfile {
            name: "José Alba".into(),
            email: Some("jose@example.com".into()),
            accent_hex: Some("#0ea5e9".into()),
        })
        .unwrap();

    let report = first.app.dispatch(ExportVault {}).unwrap();
    assert_eq!(report.hosts, 1);
    assert_eq!(report.snippets, 1);
    assert!(report.has_profile);
    assert_eq!(report.path, "memoria");

    let document = first.vault.document().expect("el export debe escribir un documento");
    assert_eq!(document.version, 1);
    assert_eq!(document.exported_at, "2023-11-14T22:13:20+00:00");
    assert_eq!(document.hosts.len(), 1);
    assert_eq!(document.hosts[0].hostname, "prod.example.com");
    assert!(document.hosts[0].favorite);
    assert_eq!(document.snippets[0].name, "Desplegar api");
    assert_eq!(document.profile.as_ref().unwrap().email.as_deref(), Some("jose@example.com"));

    // A second installation (fresh repositories) imports the same document.
    let second = fixture_with_vault(Arc::clone(&first.vault));
    let imported = second.app.dispatch(ImportVault { replace_profile: true }).unwrap();
    assert_eq!(
        imported,
        arka_application::VaultImportReport {
            hosts_imported: 1,
            hosts_skipped: 0,
            snippets_imported: 1,
            snippets_skipped: 0,
            profile_imported: true,
            errors: Vec::new(),
        }
    );

    let hosts = second.app.query(ListHosts).unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].name, "Producción");
    assert_eq!(hosts[0].hostname, "prod.example.com");
    assert_eq!(hosts[0].port, 2222);
    assert_eq!(hosts[0].username, "deploy");
    assert_eq!(hosts[0].auth_kind, "password");
    assert_eq!(hosts[0].tags, vec!["prod".to_owned(), "web".to_owned()]);
    assert_eq!(hosts[0].group.as_deref(), Some("AWS"));
    assert!(hosts[0].favorite);
    assert!(!hosts[0].has_password, "el vault no migra secretos");

    let snippets = second.app.query(ListSnippets).unwrap();
    assert_eq!(snippets.len(), 1);
    assert_eq!(snippets[0].name, "Desplegar api");
    assert_eq!(snippets[0].command, "kubectl rollout restart deploy/api");
    assert_eq!(snippets[0].tags, vec!["ops".to_owned()]);

    let profile = second.app.query(GetProfile).unwrap().unwrap();
    assert_eq!(profile.name, "José Alba");
    assert_eq!(profile.accent_hex, "#0ea5e9");
    assert!(profile.is_gravatar);
}

#[test]
fn vault_import_skips_duplicate_hosts_and_snippets() {
    let fixture = fixture();
    fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();
    fixture
        .app
        .dispatch(create_snippet_command("Desplegar api", "kubectl rollout restart deploy/api"))
        .unwrap();

    let document = VaultDocument {
        version: 1,
        exported_at: "2023-11-14T22:13:20+00:00".into(),
        hosts: vec![
            VaultHost {
                name: "Producción repetida".into(),
                hostname: "PROD.example.com".into(),
                port: 2222,
                username: "deploy".into(),
                auth: AuthMethod::Password,
                tags: vec![],
                group: None,
                favorite: false,
            },
            vault_host("staging.example.com", "Staging"),
        ],
        snippets: vec![
            VaultSnippet {
                name: "Desplegar api".into(),
                command: "kubectl rollout restart deploy/api".into(),
                tags: vec![],
            },
            VaultSnippet {
                name: "Ver logs".into(),
                command: "kubectl logs -f deploy/api".into(),
                tags: vec!["k8s".into()],
            },
        ],
        profile: None,
    };
    fixture.vault.write(&document).unwrap();

    let report = fixture.app.dispatch(ImportVault { replace_profile: false }).unwrap();

    assert_eq!(report.hosts_imported, 1);
    assert_eq!(report.hosts_skipped, 1);
    assert_eq!(report.snippets_imported, 1);
    assert_eq!(report.snippets_skipped, 1);
    assert!(!report.profile_imported);
    assert!(report.errors.is_empty());
    assert_eq!(fixture.app.query(ListHosts).unwrap().len(), 2);
    assert_eq!(fixture.app.query(ListSnippets).unwrap().len(), 2);
}

#[test]
fn vault_import_validates_items_and_keeps_going() {
    let fixture = fixture();
    let document = VaultDocument {
        version: 1,
        exported_at: "2023-11-14T22:13:20+00:00".into(),
        hosts: vec![
            VaultHost { hostname: "bad host".into(), ..vault_host("bad host", "Malo") },
            vault_host("good.example.com", "Bueno"),
        ],
        snippets: vec![
            VaultSnippet { name: "  ".into(), command: "ls".into(), tags: vec![] },
            VaultSnippet { name: "Listar".into(), command: "ls -la".into(), tags: vec![] },
        ],
        profile: Some(VaultProfile { name: "  ".into(), email: None, accent: None }),
    };
    fixture.vault.write(&document).unwrap();

    let report = fixture.app.dispatch(ImportVault { replace_profile: true }).unwrap();

    assert_eq!(report.hosts_imported, 1);
    assert_eq!(report.hosts_skipped, 0);
    assert_eq!(report.snippets_imported, 1);
    assert_eq!(report.snippets_skipped, 0);
    assert!(!report.profile_imported);
    assert_eq!(report.errors.len(), 3, "un error por host, snippet y perfil: {:?}", report.errors);
    assert_eq!(fixture.app.query(ListHosts).unwrap()[0].name, "Bueno");
    assert!(fixture.app.query(GetProfile).unwrap().is_none());
}

#[test]
fn vault_import_does_not_overwrite_an_existing_profile_unless_requested() {
    let fixture = fixture();
    fixture
        .app
        .dispatch(SaveProfile { name: "Local".into(), email: None, accent_hex: None })
        .unwrap();
    fixture
        .vault
        .write(&VaultDocument {
            version: 1,
            exported_at: "2023-11-14T22:13:20+00:00".into(),
            hosts: vec![],
            snippets: vec![],
            profile: Some(VaultProfile {
                name: "Importado".into(),
                email: Some("importado@example.com".into()),
                accent: Some("#f97316".into()),
            }),
        })
        .unwrap();

    let report = fixture.app.dispatch(ImportVault { replace_profile: false }).unwrap();
    assert!(!report.profile_imported);
    assert_eq!(fixture.app.query(GetProfile).unwrap().unwrap().name, "Local");

    let report = fixture.app.dispatch(ImportVault { replace_profile: true }).unwrap();
    assert!(report.profile_imported);
    assert_eq!(fixture.app.query(GetProfile).unwrap().unwrap().name, "Importado");
}

#[test]
fn vault_import_without_a_document_returns_a_spanish_error() {
    let fixture = fixture();
    let error = fixture.app.dispatch(ImportVault { replace_profile: false }).unwrap_err();
    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("vault"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Local git operations (ARK-602)
// ---------------------------------------------------------------------------

fn git_file(path: &str, status: &str, staged: bool) -> GitFileChange {
    GitFileChange { path: path.into(), status: status.into(), staged }
}

#[test]
fn git_status_returns_the_reported_changes() {
    let fixture = fixture();
    let changes =
        vec![git_file("src/main.rs", "modificado", false), git_file("nuevo.txt", "añadido", true)];
    fixture.git_ops.set_files(changes.clone());

    let reported = fixture.app.dispatch(GitStatus { root: "/repo".into() }).unwrap();

    assert_eq!(reported, changes);
}

#[test]
fn git_diff_forwards_root_file_and_stage_flag() {
    let fixture = fixture();
    fixture.git_ops.set_diff("@@ -1 +1 @@\n-hola\n+adios\n");

    let diff = fixture
        .app
        .dispatch(GitDiff { root: "/repo".into(), file: "src/main.rs".into(), staged: true })
        .unwrap();

    assert!(diff.contains("+adios"), "diff inesperado: {diff}");
    assert_eq!(
        fixture.git_ops.diffs.lock().unwrap().as_slice(),
        &[("/repo".to_owned(), "src/main.rs".to_owned(), true)]
    );
}

#[test]
fn git_stage_and_unstage_are_delegated_with_the_file() {
    let fixture = fixture();

    fixture.app.dispatch(GitStage { root: "/repo".into(), file: "src/main.rs".into() }).unwrap();
    fixture.app.dispatch(GitUnstage { root: "/repo".into(), file: "README.md".into() }).unwrap();

    assert_eq!(
        fixture.git_ops.staged.lock().unwrap().as_slice(),
        &[("/repo".to_owned(), "src/main.rs".to_owned())]
    );
    assert_eq!(
        fixture.git_ops.unstaged.lock().unwrap().as_slice(),
        &[("/repo".to_owned(), "README.md".to_owned())]
    );
}

#[test]
fn git_commit_returns_the_output_and_records_the_message() {
    let fixture = fixture();

    let output = fixture
        .app
        .dispatch(GitCommit { root: "/repo".into(), message: "feat: nuevo archivo".into() })
        .unwrap();

    assert_eq!(output, "abc1234");
    assert_eq!(
        fixture.git_ops.commits.lock().unwrap().as_slice(),
        &[("/repo".to_owned(), "feat: nuevo archivo".to_owned())]
    );
}

#[test]
fn git_commit_rejects_a_blank_message() {
    let fixture = fixture();

    let error = fixture
        .app
        .dispatch(GitCommit { root: "/repo".into(), message: "   ".into() })
        .unwrap_err();

    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("mensaje"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
    assert!(fixture.git_ops.commits.lock().unwrap().is_empty(), "no se commitea en blanco");
}

#[test]
fn git_branches_returns_the_reported_branches() {
    let fixture = fixture();
    let branches = vec![
        GitBranch { name: "main".into(), current: true },
        GitBranch { name: "feature/x".into(), current: false },
    ];
    fixture.git_ops.set_branches(branches.clone());

    let reported = fixture.app.dispatch(GitBranches { root: "/repo".into() }).unwrap();

    assert_eq!(reported, branches);
}

#[test]
fn git_checkout_forwards_root_branch_and_create_flag() {
    let fixture = fixture();

    fixture
        .app
        .dispatch(GitCheckout { root: "/repo".into(), branch: "main".into(), create: false })
        .unwrap();
    fixture
        .app
        .dispatch(GitCheckout { root: "/repo".into(), branch: "feature".into(), create: true })
        .unwrap();

    assert_eq!(
        fixture.git_ops.checkouts.lock().unwrap().as_slice(),
        &[
            ("/repo".to_owned(), "main".to_owned(), false),
            ("/repo".to_owned(), "feature".to_owned(), true)
        ]
    );
}

#[test]
fn git_checkout_rejects_a_blank_branch_without_touching_git() {
    let fixture = fixture();

    let error = fixture
        .app
        .dispatch(GitCheckout { root: "/repo".into(), branch: "   ".into(), create: true })
        .unwrap_err();

    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("rama"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
    assert!(
        fixture.git_ops.checkouts.lock().unwrap().is_empty(),
        "no se debe invocar git con una rama vacía"
    );
}

#[test]
fn git_errors_are_surfaced_as_spanish_application_errors() {
    let fixture = fixture();
    fixture.git_ops.fail_with(GitOpsError::new("no es un repositorio git"));

    let error = fixture.app.dispatch(GitStatus { root: "/tmp".into() }).unwrap_err();

    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("no es un repositorio"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

fn git_worktree(path: &str, branch: Option<&str>, is_main: bool) -> GitWorktree {
    GitWorktree {
        path: path.into(),
        branch: branch.map(Into::into),
        head: Some("abc1234".into()),
        is_main,
    }
}

#[test]
fn git_worktrees_returns_the_reported_worktrees() {
    let fixture = fixture();
    let worktrees = vec![
        git_worktree("/repo", Some("main"), true),
        git_worktree("/repo-feature", Some("feature/x"), false),
    ];
    fixture.git_ops.set_worktrees(worktrees.clone());

    let reported = fixture.app.dispatch(GitWorktrees { root: "/repo".into() }).unwrap();

    assert_eq!(reported, worktrees);
}

#[test]
fn git_worktree_add_forwards_root_path_branch_and_create_flag() {
    let fixture = fixture();

    fixture
        .app
        .dispatch(GitWorktreeAdd {
            root: "/repo".into(),
            path: "/repo-wt".into(),
            branch: Some("feature/wt".into()),
            create_branch: true,
        })
        .unwrap();
    fixture
        .app
        .dispatch(GitWorktreeAdd {
            root: "/repo".into(),
            path: "/repo-detached".into(),
            branch: None,
            create_branch: false,
        })
        .unwrap();

    assert_eq!(
        fixture.git_ops.worktree_adds.lock().unwrap().as_slice(),
        &[
            ("/repo".to_owned(), "/repo-wt".to_owned(), Some("feature/wt".to_owned()), true),
            ("/repo".to_owned(), "/repo-detached".to_owned(), None, false),
        ]
    );
}

#[test]
fn git_worktree_add_rejects_a_blank_path_without_touching_git() {
    let fixture = fixture();

    let error = fixture
        .app
        .dispatch(GitWorktreeAdd {
            root: "/repo".into(),
            path: "   ".into(),
            branch: None,
            create_branch: false,
        })
        .unwrap_err();

    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("ruta"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
    assert!(
        fixture.git_ops.worktree_adds.lock().unwrap().is_empty(),
        "no se debe invocar git con una ruta vacía"
    );
}

#[test]
fn git_worktree_add_requires_a_branch_when_creating_one() {
    let fixture = fixture();

    let error = fixture
        .app
        .dispatch(GitWorktreeAdd {
            root: "/repo".into(),
            path: "/repo-wt".into(),
            branch: Some("  ".into()),
            create_branch: true,
        })
        .unwrap_err();

    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("rama"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
    assert!(fixture.git_ops.worktree_adds.lock().unwrap().is_empty());
}

#[test]
fn git_worktree_remove_forwards_root_path_and_force() {
    let fixture = fixture();

    fixture
        .app
        .dispatch(GitWorktreeRemove { root: "/repo".into(), path: "/repo-wt".into(), force: true })
        .unwrap();

    assert_eq!(
        fixture.git_ops.worktree_removals.lock().unwrap().as_slice(),
        &[("/repo".to_owned(), "/repo-wt".to_owned(), true)]
    );
}

#[test]
fn git_submodules_returns_the_reported_submodules() {
    let fixture = fixture();
    let submodules = vec![
        GitSubmodule {
            path: "vendor/lib".into(),
            url: "https://example.com/lib.git".into(),
            commit: "abc1234".into(),
            initialized: true,
        },
        GitSubmodule {
            path: "vendor/pending".into(),
            url: "../pending.git".into(),
            commit: "def5678".into(),
            initialized: false,
        },
    ];
    fixture.git_ops.set_submodules(submodules.clone());

    let reported = fixture.app.dispatch(GitSubmodules { root: "/repo".into() }).unwrap();

    assert_eq!(reported, submodules);
}

#[test]
fn git_submodule_update_forwards_init_and_recursive() {
    let fixture = fixture();

    fixture
        .app
        .dispatch(GitSubmoduleUpdate { root: "/repo".into(), init: true, recursive: true })
        .unwrap();
    fixture
        .app
        .dispatch(GitSubmoduleUpdate { root: "/repo".into(), init: false, recursive: false })
        .unwrap();

    assert_eq!(
        fixture.git_ops.submodule_updates.lock().unwrap().as_slice(),
        &[("/repo".to_owned(), true, true), ("/repo".to_owned(), false, false)]
    );
}

#[test]
fn git_worktree_and_submodule_errors_are_surfaced() {
    let fixture = fixture();
    fixture.git_ops.fail_with(GitOpsError::new("no es un repositorio git"));

    let worktrees = fixture.app.dispatch(GitWorktrees { root: "/tmp".into() }).unwrap_err();
    match worktrees {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("no es un repositorio"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }

    let update = fixture
        .app
        .dispatch(GitSubmoduleUpdate { root: "/tmp".into(), init: true, recursive: true })
        .unwrap_err();
    assert!(matches!(update, arka_application::ApplicationError::InvalidInput(_)));
}

// ---------------------------------------------------------------------------
// SFTP file transfer (ARK-111)
// ---------------------------------------------------------------------------

fn remote_entry(name: &str, is_dir: bool) -> RemoteEntry {
    RemoteEntry {
        name: name.into(),
        path: format!("/srv/{name}"),
        is_dir,
        size: if is_dir { 0 } else { 1_024 },
        modified: Some(1_700_000_000),
    }
}

#[test]
fn sftp_list_loads_the_host_and_returns_entries() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();
    let entries = vec![remote_entry("app", true), remote_entry("notas.txt", false)];
    fixture.file_transfer.set_entries(entries.clone());

    let listed = fixture.app.dispatch(SftpList { host_id: id, path: "/srv".into() }).unwrap();

    assert_eq!(listed, entries);
}

#[test]
fn sftp_read_uses_the_default_limit_and_caps_large_requests() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();
    fixture.file_transfer.set_content(b"hola");

    let data = fixture
        .app
        .dispatch(SftpRead { host_id: id, path: "/srv/notas.txt".into(), max_bytes: None })
        .unwrap();
    assert_eq!(data, b"hola");

    fixture
        .app
        .dispatch(SftpRead {
            host_id: id,
            path: "/srv/notas.txt".into(),
            max_bytes: Some(u64::MAX),
        })
        .unwrap();

    let reads = fixture.file_transfer.reads.lock().unwrap();
    assert_eq!(reads[0].2, arka_application::DEFAULT_FILE_READ_LIMIT);
    assert_eq!(reads[1].2, arka_application::MAX_FILE_READ_LIMIT);
}

#[test]
fn sftp_write_mkdir_rename_and_delete_are_forwarded() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();

    fixture
        .app
        .dispatch(SftpWrite {
            host_id: id,
            path: "/srv/notas.txt".into(),
            data: b"contenido".to_vec(),
        })
        .unwrap();
    fixture.app.dispatch(SftpMkdir { host_id: id, path: "/srv/nuevo".into() }).unwrap();
    fixture
        .app
        .dispatch(SftpRename {
            host_id: id,
            from: "/srv/notas.txt".into(),
            to: "/srv/notas.bak".into(),
        })
        .unwrap();
    fixture
        .app
        .dispatch(SftpDelete { host_id: id, path: "/srv/nuevo".into(), is_dir: true })
        .unwrap();

    assert_eq!(
        fixture.file_transfer.writes.lock().unwrap().as_slice(),
        &[(id, "/srv/notas.txt".to_owned(), b"contenido".to_vec())]
    );
    assert_eq!(
        fixture.file_transfer.mkdirs.lock().unwrap().as_slice(),
        &[(id, "/srv/nuevo".to_owned())]
    );
    assert_eq!(
        fixture.file_transfer.renames.lock().unwrap().as_slice(),
        &[(id, "/srv/notas.txt".to_owned(), "/srv/notas.bak".to_owned())]
    );
    assert_eq!(
        fixture.file_transfer.deletes.lock().unwrap().as_slice(),
        &[(id, "/srv/nuevo".to_owned(), true)]
    );
}

#[test]
fn sftp_rejects_an_empty_path_without_calling_the_adapter() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();

    let error = fixture.app.dispatch(SftpList { host_id: id, path: String::new() }).unwrap_err();

    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("vacía"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
    assert!(fixture.file_transfer.reads.lock().unwrap().is_empty());
}

#[test]
fn sftp_on_unknown_host_returns_not_found() {
    let fixture = fixture();
    let unknown = HostId::new();

    let error =
        fixture.app.dispatch(SftpList { host_id: unknown, path: "/srv".into() }).unwrap_err();

    assert!(matches!(error, arka_application::ApplicationError::HostNotFound(id) if id == unknown));
}

#[test]
fn sftp_errors_are_surfaced_as_spanish_application_errors() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();
    fixture.file_transfer.fail_with(FileTransferError::new("el servidor rechazó la ruta"));

    let error =
        fixture.app.dispatch(SftpMkdir { host_id: id, path: "/srv/nuevo".into() }).unwrap_err();

    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("rechazó la ruta"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// TCP port forwarding (ARK-110)
// ---------------------------------------------------------------------------

fn local_forward_rule() -> ForwardRule {
    ForwardRule::Local {
        bind: "127.0.0.1".into(),
        bind_port: 8080,
        target_host: "db.internal".into(),
        target_port: 5432,
    }
}

#[test]
fn forward_start_lists_and_stops_the_rule() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();

    let handle =
        fixture.app.dispatch(ForwardStart { host_id: id, rule: local_forward_rule() }).unwrap();

    let active = fixture.app.dispatch(ForwardList).unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].handle, handle);
    assert_eq!(active[0].host_id, id);
    assert_eq!(active[0].rule, local_forward_rule());

    fixture.app.dispatch(ForwardStop { handle }).unwrap();
    assert!(fixture.app.dispatch(ForwardList).unwrap().is_empty());
}

#[test]
fn forward_start_rejects_an_invalid_rule_before_the_adapter() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();
    let rule = ForwardRule::Local {
        bind: "0.0.0.0".into(),
        bind_port: 8080,
        target_host: "db.internal".into(),
        target_port: 5432,
    };

    let error = fixture.app.dispatch(ForwardStart { host_id: id, rule }).unwrap_err();

    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("loopback"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
    assert!(fixture.port_forwarder.active().is_empty());
}

#[test]
fn forward_adapter_errors_are_surfaced_as_spanish_application_errors() {
    let fixture = fixture();
    let id = fixture.app.dispatch(create_host_command("prod.example.com")).unwrap();
    fixture.port_forwarder.fail_with(ForwardError::Unsupported("reenvío remoto (-R)".into()));

    let error =
        fixture.app.dispatch(ForwardStart { host_id: id, rule: local_forward_rule() }).unwrap_err();

    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("no soportado"), "mensaje inesperado: {message}");
            assert!(message.contains("remoto"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

#[test]
fn forward_stop_of_an_unknown_handle_reports_the_error() {
    let fixture = fixture();
    let handle = ForwardHandle::new(ForwardId::new(99));

    let error = fixture.app.dispatch(ForwardStop { handle }).unwrap_err();

    match error {
        arka_application::ApplicationError::InvalidInput(message) => {
            assert!(message.contains("no existe el reenvío 99"), "mensaje inesperado: {message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

#[test]
fn forward_start_on_unknown_host_returns_not_found() {
    let fixture = fixture();
    let unknown = HostId::new();

    let error = fixture
        .app
        .dispatch(ForwardStart { host_id: unknown, rule: local_forward_rule() })
        .unwrap_err();

    assert!(matches!(error, arka_application::ApplicationError::HostNotFound(id) if id == unknown));
    assert!(fixture.port_forwarder.active().is_empty());
}

// Small convenience used by one test.
impl Fixture {
    fn apps_hosts_empty(&self) -> bool {
        self.hosts.list().unwrap().is_empty()
    }
}

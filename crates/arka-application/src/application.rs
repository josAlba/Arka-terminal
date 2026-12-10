use std::sync::Arc;

use crate::{
    commands::{
        CloseSession, CloseSessionHandler, CollectMetrics, CollectMetricsHandler, ConnectHost,
        ConnectHostHandler, CreateHost, CreateHostHandler, CreateProfile, CreateProfileHandler,
        CreateSnippet, CreateSnippetHandler, DeleteHost, DeleteHostHandler, DeleteProfile,
        DeleteProfileHandler, DeleteSnippet, DeleteSnippetHandler, DuplicateHost,
        DuplicateHostHandler, ExportVault, ExportVaultHandler, ForwardList, ForwardListHandler,
        ForwardStart, ForwardStartHandler, ForwardStop, ForwardStopHandler, GitBranches,
        GitBranchesHandler, GitCheckout, GitCheckoutHandler, GitCommit, GitCommitHandler, GitDiff,
        GitDiffHandler, GitStage, GitStageHandler, GitStatus, GitStatusHandler, GitSubmoduleUpdate,
        GitSubmoduleUpdateHandler, GitSubmodules, GitSubmodulesHandler, GitUnstage,
        GitUnstageHandler, GitWorktreeAdd, GitWorktreeAddHandler, GitWorktreeRemove,
        GitWorktreeRemoveHandler, GitWorktrees, GitWorktreesHandler, ImportSshConfig,
        ImportSshConfigHandler, ImportVault, ImportVaultHandler, InspectRemoteWorkspace,
        InspectRemoteWorkspaceHandler, InspectWorkspace, InspectWorkspaceHandler,
        OpenLocalTerminal, OpenLocalTerminalHandler, QuickConnect, QuickConnectHandler,
        ResizeSession, ResizeSessionHandler, SaveProfile, SaveProfileHandler, SetActiveProfile,
        SetActiveProfileHandler, SetFavoriteHost, SetFavoriteHostHandler, SftpDelete,
        SftpDeleteHandler, SftpList, SftpListHandler, SftpMkdir, SftpMkdirHandler, SftpRead,
        SftpReadHandler, SftpRename, SftpRenameHandler, SftpWrite, SftpWriteHandler, UpdateHost,
        UpdateHostHandler, UpdateProfileAvatar, UpdateProfileAvatarHandler, UpdateSnippet,
        UpdateSnippetHandler, WriteToSession, WriteToSessionHandler,
    },
    cqrs::{Command, CommandBus, Query, QueryBus},
    error::ApplicationError,
    ports::{
        Clock, FileTransfer, GitOperations, HostRepository, IdGenerator, KnownHostsInspector,
        MetricsProbe, PortForwarder, ProfileRepository, RemoteWorkspaceInspector, SecretStore,
        SessionRepository, SnippetRepository, SshConfigImporter, TerminalBackend, VaultStore,
        WorkspaceInspector,
    },
    queries::{
        GetHost, GetHostHandler, GetKnownHostKeys, GetKnownHostKeysHandler, GetProfile,
        GetProfileHandler, GetSession, GetSessionHandler, ListHosts, ListHostsHandler,
        ListProfiles, ListProfilesHandler, ListSessions, ListSessionsHandler, ListSnippets,
        ListSnippetsHandler,
    },
};

/// All adapters and services the application needs. Built once in `main`.
pub struct Dependencies {
    pub hosts: Arc<dyn HostRepository>,
    pub profiles: Arc<dyn ProfileRepository>,
    pub sessions: Arc<dyn SessionRepository>,
    pub snippets: Arc<dyn SnippetRepository>,
    pub secrets: Arc<dyn SecretStore>,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdGenerator>,
    pub terminal: Arc<dyn TerminalBackend>,
    pub metrics: Arc<dyn MetricsProbe>,
    pub inspector: Arc<dyn WorkspaceInspector>,
    pub remote_inspector: Arc<dyn RemoteWorkspaceInspector>,
    pub ssh_config: Arc<dyn SshConfigImporter>,
    pub known_hosts: Arc<dyn KnownHostsInspector>,
    pub vault: Arc<dyn VaultStore>,
    pub git_ops: Arc<dyn GitOperations>,
    pub file_transfer: Arc<dyn FileTransfer>,
    pub port_forwarder: Arc<dyn PortForwarder>,
}

/// Composition root for the CQRS buses.
pub struct Application {
    commands: CommandBus,
    queries: QueryBus,
    terminal: Arc<dyn TerminalBackend>,
    metrics: Arc<dyn MetricsProbe>,
    inspector: Arc<dyn WorkspaceInspector>,
    file_transfer: Arc<dyn FileTransfer>,
    port_forwarder: Arc<dyn PortForwarder>,
}

impl Application {
    #[must_use]
    pub fn new(deps: Dependencies) -> Self {
        let mut commands = CommandBus::new();
        commands.register::<CreateHost, _>(CreateHostHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.secrets),
            Arc::clone(&deps.clock),
            Arc::clone(&deps.ids),
        ));
        commands.register::<UpdateHost, _>(UpdateHostHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.secrets),
            Arc::clone(&deps.clock),
        ));
        commands.register::<DeleteHost, _>(DeleteHostHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.secrets),
        ));
        commands.register::<SetFavoriteHost, _>(SetFavoriteHostHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.clock),
        ));
        commands.register::<DuplicateHost, _>(DuplicateHostHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.secrets),
            Arc::clone(&deps.clock),
            Arc::clone(&deps.ids),
        ));
        commands.register::<ImportSshConfig, _>(ImportSshConfigHandler::new(
            Arc::clone(&deps.ssh_config),
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.clock),
            Arc::clone(&deps.ids),
        ));
        commands.register::<SaveProfile, _>(SaveProfileHandler::new(
            Arc::clone(&deps.profiles),
            Arc::clone(&deps.clock),
            Arc::clone(&deps.ids),
        ));
        commands.register::<UpdateProfileAvatar, _>(UpdateProfileAvatarHandler::new(
            Arc::clone(&deps.profiles),
            Arc::clone(&deps.clock),
        ));
        commands.register::<CreateProfile, _>(CreateProfileHandler::new(
            Arc::clone(&deps.profiles),
            Arc::clone(&deps.clock),
            Arc::clone(&deps.ids),
        ));
        commands.register::<SetActiveProfile, _>(SetActiveProfileHandler::new(Arc::clone(
            &deps.profiles,
        )));
        commands.register::<DeleteProfile, _>(DeleteProfileHandler::new(Arc::clone(
            &deps.profiles,
        )));
        commands.register::<ConnectHost, _>(ConnectHostHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.secrets),
            Arc::clone(&deps.sessions),
            Arc::clone(&deps.terminal),
            Arc::clone(&deps.clock),
            Arc::clone(&deps.ids),
        ));
        commands.register::<OpenLocalTerminal, _>(OpenLocalTerminalHandler::new(
            Arc::clone(&deps.sessions),
            Arc::clone(&deps.terminal),
            Arc::clone(&deps.clock),
            Arc::clone(&deps.ids),
        ));
        commands.register::<QuickConnect, _>(QuickConnectHandler::new(
            Arc::clone(&deps.sessions),
            Arc::clone(&deps.terminal),
            Arc::clone(&deps.clock),
            Arc::clone(&deps.ids),
        ));
        commands
            .register::<WriteToSession, _>(WriteToSessionHandler::new(Arc::clone(&deps.terminal)));
        commands
            .register::<ResizeSession, _>(ResizeSessionHandler::new(Arc::clone(&deps.terminal)));
        commands.register::<CloseSession, _>(CloseSessionHandler::new(
            Arc::clone(&deps.sessions),
            Arc::clone(&deps.terminal),
            Arc::clone(&deps.clock),
        ));
        commands.register::<CollectMetrics, _>(CollectMetricsHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.secrets),
            Arc::clone(&deps.metrics),
        ));
        commands.register::<InspectWorkspace, _>(InspectWorkspaceHandler::new(Arc::clone(
            &deps.inspector,
        )));
        commands.register::<InspectRemoteWorkspace, _>(InspectRemoteWorkspaceHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.remote_inspector),
        ));
        commands.register::<GitStatus, _>(GitStatusHandler::new(Arc::clone(&deps.git_ops)));
        commands.register::<GitDiff, _>(GitDiffHandler::new(Arc::clone(&deps.git_ops)));
        commands.register::<GitStage, _>(GitStageHandler::new(Arc::clone(&deps.git_ops)));
        commands.register::<GitUnstage, _>(GitUnstageHandler::new(Arc::clone(&deps.git_ops)));
        commands.register::<GitCommit, _>(GitCommitHandler::new(Arc::clone(&deps.git_ops)));
        commands.register::<GitBranches, _>(GitBranchesHandler::new(Arc::clone(&deps.git_ops)));
        commands.register::<GitCheckout, _>(GitCheckoutHandler::new(Arc::clone(&deps.git_ops)));
        commands.register::<GitWorktrees, _>(GitWorktreesHandler::new(Arc::clone(&deps.git_ops)));
        commands
            .register::<GitWorktreeAdd, _>(GitWorktreeAddHandler::new(Arc::clone(&deps.git_ops)));
        commands.register::<GitWorktreeRemove, _>(GitWorktreeRemoveHandler::new(Arc::clone(
            &deps.git_ops,
        )));
        commands.register::<GitSubmodules, _>(GitSubmodulesHandler::new(Arc::clone(&deps.git_ops)));
        commands.register::<GitSubmoduleUpdate, _>(GitSubmoduleUpdateHandler::new(Arc::clone(
            &deps.git_ops,
        )));
        commands.register::<SftpList, _>(SftpListHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.file_transfer),
        ));
        commands.register::<SftpRead, _>(SftpReadHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.file_transfer),
        ));
        commands.register::<SftpWrite, _>(SftpWriteHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.file_transfer),
        ));
        commands.register::<SftpMkdir, _>(SftpMkdirHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.file_transfer),
        ));
        commands.register::<SftpRename, _>(SftpRenameHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.file_transfer),
        ));
        commands.register::<SftpDelete, _>(SftpDeleteHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.file_transfer),
        ));
        commands.register::<ForwardStart, _>(ForwardStartHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.port_forwarder),
        ));
        commands
            .register::<ForwardStop, _>(ForwardStopHandler::new(Arc::clone(&deps.port_forwarder)));
        commands
            .register::<ForwardList, _>(ForwardListHandler::new(Arc::clone(&deps.port_forwarder)));
        commands.register::<CreateSnippet, _>(CreateSnippetHandler::new(
            Arc::clone(&deps.snippets),
            Arc::clone(&deps.clock),
            Arc::clone(&deps.ids),
        ));
        commands.register::<UpdateSnippet, _>(UpdateSnippetHandler::new(
            Arc::clone(&deps.snippets),
            Arc::clone(&deps.clock),
        ));
        commands
            .register::<DeleteSnippet, _>(DeleteSnippetHandler::new(Arc::clone(&deps.snippets)));

        commands.register::<ExportVault, _>(ExportVaultHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.snippets),
            Arc::clone(&deps.profiles),
            Arc::clone(&deps.vault),
            Arc::clone(&deps.clock),
        ));
        commands.register::<ImportVault, _>(ImportVaultHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.snippets),
            Arc::clone(&deps.profiles),
            Arc::clone(&deps.vault),
            Arc::clone(&deps.clock),
            Arc::clone(&deps.ids),
        ));

        let mut queries = QueryBus::new();
        queries.register::<ListHosts, _>(ListHostsHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.secrets),
        ));
        queries.register::<GetHost, _>(GetHostHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.secrets),
        ));
        queries.register::<GetProfile, _>(GetProfileHandler::new(Arc::clone(&deps.profiles)));
        queries.register::<ListProfiles, _>(ListProfilesHandler::new(Arc::clone(&deps.profiles)));
        queries.register::<ListSessions, _>(ListSessionsHandler::new(Arc::clone(&deps.sessions)));
        queries.register::<GetSession, _>(GetSessionHandler::new(Arc::clone(&deps.sessions)));
        queries.register::<GetKnownHostKeys, _>(GetKnownHostKeysHandler::new(
            Arc::clone(&deps.hosts),
            Arc::clone(&deps.known_hosts),
        ));
        queries.register::<ListSnippets, _>(ListSnippetsHandler::new(Arc::clone(&deps.snippets)));

        Self {
            commands,
            queries,
            terminal: deps.terminal,
            metrics: deps.metrics,
            inspector: deps.inspector,
            file_transfer: deps.file_transfer,
            port_forwarder: deps.port_forwarder,
        }
    }

    pub fn dispatch<C: Command>(&self, command: C) -> Result<C::Output, ApplicationError> {
        self.commands.dispatch(command)
    }

    pub fn query<Q: Query>(&self, query: Q) -> Result<Q::Output, ApplicationError> {
        self.queries.dispatch(query)
    }

    #[must_use]
    pub fn terminal(&self) -> &Arc<dyn TerminalBackend> {
        &self.terminal
    }

    #[must_use]
    pub fn metrics(&self) -> &Arc<dyn MetricsProbe> {
        &self.metrics
    }

    #[must_use]
    pub fn inspector(&self) -> &Arc<dyn WorkspaceInspector> {
        &self.inspector
    }

    #[must_use]
    pub fn file_transfer(&self) -> &Arc<dyn FileTransfer> {
        &self.file_transfer
    }

    #[must_use]
    pub fn port_forwarder(&self) -> &Arc<dyn PortForwarder> {
        &self.port_forwarder
    }

    #[must_use]
    pub const fn commands(&self) -> &CommandBus {
        &self.commands
    }

    #[must_use]
    pub const fn queries(&self) -> &QueryBus {
        &self.queries
    }
}

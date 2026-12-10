//! Arka application layer.
//!
//! Implements a CQRS split: commands mutate state and return a result, queries
//! read state and never mutate it. Ports are defined as traits so the
//! infrastructure layer (SSH, SQLite, PTY, egui) can be replaced in tests.

// Production code must not panic on unwrap/expect; tests keep the ergonomic version.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

pub mod application;
pub mod commands;
pub mod cqrs;
pub mod error;
pub mod osc133;
pub mod osc7;
pub mod ports;
pub mod queries;
pub mod ssh_manager;
pub mod views;

pub use application::{Application, Dependencies};
pub use commands::*;
pub use cqrs::{Command, CommandBus, CommandHandler, Query, QueryBus, QueryHandler};
pub use error::ApplicationError;
pub use osc133::{Osc133Event, Osc133Parser};
pub use osc7::{CwdUpdate, Osc7Parser};
pub use ports::{
    clamp_read_limit, validate_forward_rule, validate_remote_path, ActiveForward, Clock,
    FileTransfer, FileTransferError, ForwardError, ForwardHandle, ForwardId, ForwardRule,
    GitBranch, GitFileChange, GitOperations, GitOpsError, GitSubmodule, GitWorktree,
    HostRepository, IdGenerator, ImportedHost, KnownHostKeyView, KnownHostsError,
    KnownHostsInspector, MetricsProbe, MetricsTarget, PortForwarder, ProbeError, ProfileRepository,
    RemoteAuth, RemoteEntry, RemoteWorkspaceInspector, RepositoryError, SecretError, SecretStore,
    SessionRepository, SnippetRepository, SshConfigError, SshConfigImporter, TerminalBackend,
    TerminalError, TerminalEvent, TerminalSpec, VaultDocument, VaultError, VaultHost, VaultProfile,
    VaultSnippet, VaultStore, WorkspaceError, WorkspaceInspector, DEFAULT_FILE_READ_LIMIT,
    MAX_FILE_READ_LIMIT, VAULT_VERSION,
};
pub use queries::*;
pub use ssh_manager::{
    SshAuthKind, SshChannelEvent, SshChannelId, SshChannelRequest, SshConnectionKey,
    SshConnectionManager, SshManagerError, SshTransportState,
};
pub use views::{HostView, ProfileView, SessionView, SnippetView};

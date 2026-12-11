//! Concrete adapters for Arka.
//!
//! * `SqliteStore` — hosts, profile and session persistence.
//! * `FileSecretStore` — host passwords in a `0600` JSON file.
//! * `FallbackSecretStore` — OS keyring first, `0600` file as fallback.
//! * `LocalPtyBackend` — local shell through a real PTY.
//! * `SshTerminalBackend` — interactive SSH shell with `russh`.
//! * `RusshConnectionManager` — one SSH transport per key, N channels, host
//!   resolution through `RepositoryAuthResolver`.
//! * `SystemMetricsProbe` — CPU/RAM/load/latency locally and over SSH.
//! * `GitCliInspector` — repo/branch/dirty detection.
//! * `SshRemoteGitInspector` — the same detection on a remote host over the
//!   shared SSH transport.

// Production code must not panic on unwrap/expect; tests keep the ergonomic version.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

pub mod auth_prompt;
pub mod builder;
pub mod clock;
pub mod config;
pub mod diagnostics;
pub mod git_ops;
pub mod host_key_prompt;
pub mod instance_lock;
pub mod known_hosts_info;
pub mod local_terminal;
pub mod metrics;
pub mod paths;
pub mod port_forward;
pub mod profile_sync;
pub mod remote_git;
pub mod secrets;
pub mod sftp;
pub mod sqlite;
pub mod ssh;
pub mod ssh_config;
pub mod ssh_manager;
pub mod ssh_terminal;
pub mod updater;
pub mod vault_file;
pub mod workspace;

pub use auth_prompt::{
    prompt_channel as auth_prompt_channel,
    prompt_channel_with_timeout as auth_prompt_channel_with_timeout, AuthPromptDetails,
    AuthPromptField, AuthPromptHandle, AuthPromptRequest, AuthPromptResponse, AuthPrompter,
    AUTH_PROMPT_TIMEOUT,
};
pub use builder::{bootstrap, ArkaRuntime, BootstrapError};
pub use clock::{SystemClock, UuidIds};
pub use config::{
    ArkaConfig, EnvOverrides, ResolvedConfig, CONFIG_FILE_NAME, DEFAULT_METRICS_INTERVAL_SECONDS,
    MAX_METRICS_INTERVAL_SECONDS, MIN_METRICS_INTERVAL_SECONDS, PORTABLE_DIR_NAME,
};
pub use git_ops::CliGitOperations;
pub use host_key_prompt::{
    prompt_channel, HostKeyChallenge, HostKeyDecision, HostKeyPromptRequest, HostKeyPrompter,
    HostKeyStatus,
};
pub use known_hosts_info::FileKnownHostsInspector;
pub use local_terminal::LocalPtyBackend;
pub use metrics::SystemMetricsProbe;
pub use paths::{
    data_dir, database_path, default_data_dir, ensure_data_dir, ensure_data_dir_at, secrets_path,
};
pub use port_forward::RusshPortForwarder;
pub use remote_git::SshRemoteGitInspector;
pub use secrets::{FallbackSecretStore, FileSecretStore};
pub use sftp::RusshSftpTransfer;
pub use sqlite::SqliteStore;
pub use ssh_config::FileSshConfigImporter;
pub use ssh_manager::{RepositoryAuthResolver, RusshConnectionManager};
pub use ssh_terminal::SshTerminalBackend;
pub use vault_file::FileVaultStore;
pub use workspace::GitCliInspector;
/// Re-exported so UI code can build interactive-auth answers without taking a
/// direct `zeroize` dependency.
pub use zeroize::Zeroizing;

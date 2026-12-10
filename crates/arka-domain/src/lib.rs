//! Arka domain layer.
//!
//! This crate is pure: it has no knowledge of SSH, SQLite, egui or threads.
//! Aggregates, value objects and invariants live here and are unit-tested.

// Production code must not panic on unwrap/expect; tests keep the ergonomic version.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

pub mod host;
pub mod metrics;
pub mod profile;
pub mod session;
pub mod snippet;
pub mod workspace;

pub use host::{
    AuthMethod, DisplayName, GroupName, Host, HostError, HostId, HostUpdate, Hostname, NewHost,
    Port, Tag, Username, DEFAULT_SSH_PORT,
};
pub use metrics::{MetricsError, ServerMetrics, TopProcess};
pub use profile::{
    gravatar_hash, AccentColor, AvatarSource, Email, Profile, ProfileError, ProfileId, ProfileName,
};
pub use session::{Session, SessionError, SessionId, SessionStatus, SessionTarget};
pub use snippet::{
    Snippet, SnippetCommand, SnippetError, SnippetId, SnippetName, MAX_SNIPPET_COMMAND_LEN,
    MAX_SNIPPET_NAME_LEN,
};
pub use workspace::{GitContext, WorkspaceContext};

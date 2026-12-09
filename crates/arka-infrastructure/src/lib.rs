//! Concrete adapters for Arka.
//!
//! * `SqliteStore` — hosts, profile and session persistence.
//! * `FileSecretStore` — host passwords (0600 file; see issue for keyring).
//! * `LocalPtyBackend` — local shell through a real PTY.
//! * `SshTerminalBackend` — interactive SSH shell with `russh`.
//! * `SystemMetricsProbe` — CPU/RAM/load/latency locally and over SSH.
//! * `GitCliInspector` — repo/branch/dirty detection.

pub mod builder;
pub mod clock;
pub mod local_terminal;
pub mod metrics;
pub mod paths;
pub mod secrets;
pub mod sqlite;
pub mod ssh;
pub mod ssh_terminal;
pub mod workspace;

pub use builder::{bootstrap, ArkaRuntime, BootstrapError};
pub use clock::{SystemClock, UuidIds};
pub use local_terminal::LocalPtyBackend;
pub use metrics::SystemMetricsProbe;
pub use paths::{data_dir, database_path, ensure_data_dir, secrets_path};
pub use secrets::FileSecretStore;
pub use sqlite::SqliteStore;
pub use ssh_terminal::SshTerminalBackend;
pub use workspace::GitCliInspector;

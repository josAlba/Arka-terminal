use std::{fmt, str::FromStr};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::host::HostId;

/// Strongly typed terminal session identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(Uuid);

impl SessionId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    #[must_use]
    pub const fn from_uuid(value: Uuid) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for SessionId {
    type Err = SessionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s).map(Self).map_err(|_| SessionError::InvalidId(s.to_owned()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SessionError {
    #[error("la sesión ya está cerrada")]
    AlreadyClosed,
    #[error("identificador de sesión inválido: {0}")]
    InvalidId(String),
}

/// Where a terminal session runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionTarget {
    /// A shell running on this machine.
    Local,
    /// An SSH shell connected to a saved host.
    Remote { host_id: HostId },
}

impl SessionTarget {
    #[must_use]
    pub const fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }
}

/// Lifecycle of a terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Connecting,
    Connected,
    Closed,
    Failed,
}

impl SessionStatus {
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Connecting | Self::Connected)
    }
}

/// A terminal session tracked by the application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    id: SessionId,
    target: SessionTarget,
    status: SessionStatus,
    cwd: Option<String>,
    opened_at: DateTime<Utc>,
    last_activity_at: DateTime<Utc>,
    closed_at: Option<DateTime<Utc>>,
}

impl Session {
    #[must_use]
    pub fn open(id: SessionId, target: SessionTarget, now: DateTime<Utc>) -> Self {
        Self {
            id,
            target,
            status: SessionStatus::Connecting,
            cwd: None,
            opened_at: now,
            last_activity_at: now,
            closed_at: None,
        }
    }

    /// Rebuilds a session from persisted data.
    #[allow(clippy::too_many_arguments)]
    pub fn restore(
        id: SessionId,
        target: SessionTarget,
        status: SessionStatus,
        cwd: Option<String>,
        opened_at: DateTime<Utc>,
        last_activity_at: DateTime<Utc>,
        closed_at: Option<DateTime<Utc>>,
    ) -> Self {
        Self { id, target, status, cwd, opened_at, last_activity_at, closed_at }
    }

    pub fn mark_connected(&mut self, now: DateTime<Utc>) {
        if self.status.is_active() {
            self.status = SessionStatus::Connected;
            self.touch(now);
        }
    }

    pub fn mark_failed(&mut self, now: DateTime<Utc>) {
        if self.status.is_active() {
            self.status = SessionStatus::Failed;
            self.closed_at = Some(now);
            self.touch(now);
        }
    }

    pub fn close(&mut self, now: DateTime<Utc>) -> Result<(), SessionError> {
        if self.status == SessionStatus::Closed {
            return Err(SessionError::AlreadyClosed);
        }
        self.status = SessionStatus::Closed;
        self.closed_at = Some(now);
        self.touch(now);
        Ok(())
    }

    pub fn touch(&mut self, now: DateTime<Utc>) {
        self.last_activity_at = now;
    }

    /// Records the working directory reported by shell integration (OSC 7).
    pub fn set_cwd(&mut self, cwd: impl Into<String>, now: DateTime<Utc>) {
        let cwd = cwd.into();
        if !cwd.trim().is_empty() {
            self.cwd = Some(cwd);
            self.touch(now);
        }
    }

    #[must_use]
    pub const fn id(&self) -> SessionId {
        self.id
    }

    #[must_use]
    pub const fn target(&self) -> &SessionTarget {
        &self.target
    }

    #[must_use]
    pub const fn status(&self) -> SessionStatus {
        self.status
    }

    #[must_use]
    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    #[must_use]
    pub const fn opened_at(&self) -> DateTime<Utc> {
        self.opened_at
    }

    #[must_use]
    pub const fn last_activity_at(&self) -> DateTime<Utc> {
        self.last_activity_at
    }

    #[must_use]
    pub const fn closed_at(&self) -> Option<DateTime<Utc>> {
        self.closed_at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000, 0).expect("valid timestamp")
    }

    #[test]
    fn session_lifecycle() {
        let mut session = Session::open(SessionId::new(), SessionTarget::Local, now());
        assert_eq!(session.status(), SessionStatus::Connecting);

        session.mark_connected(now());
        assert_eq!(session.status(), SessionStatus::Connected);

        session.close(now()).unwrap();
        assert_eq!(session.status(), SessionStatus::Closed);
        assert_eq!(session.closed_at(), Some(now()));
        assert_eq!(session.close(now()), Err(SessionError::AlreadyClosed));
    }

    #[test]
    fn failed_session_cannot_reconnect() {
        let mut session = Session::open(SessionId::new(), SessionTarget::Local, now());
        session.mark_failed(now());
        session.mark_connected(now());
        assert_eq!(session.status(), SessionStatus::Failed);
    }

    #[test]
    fn cwd_is_trimmed_and_ignored_when_empty() {
        let mut session = Session::open(SessionId::new(), SessionTarget::Local, now());
        session.set_cwd("", now());
        assert_eq!(session.cwd(), None);
        session.set_cwd("/home/josalba/github/Arka-ssh", now());
        assert_eq!(session.cwd(), Some("/home/josalba/github/Arka-ssh"));
    }
}

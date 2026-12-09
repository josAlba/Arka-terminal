use arka_application::{Clock, IdGenerator};
use arka_domain::{HostId, ProfileId, SessionId};
use chrono::{DateTime, Utc};

/// Wall-clock implementation used in production.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// UUID v4 implementation used in production.
#[derive(Debug, Clone, Copy, Default)]
pub struct UuidIds;

impl IdGenerator for UuidIds {
    fn host_id(&self) -> HostId {
        HostId::new()
    }

    fn session_id(&self) -> SessionId {
        SessionId::new()
    }

    fn profile_id(&self) -> ProfileId {
        ProfileId::new()
    }
}

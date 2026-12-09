use std::{
    path::Path,
    str::FromStr,
    sync::{Mutex, MutexGuard},
};

use arka_application::{HostRepository, ProfileRepository, RepositoryError, SessionRepository};
use arka_domain::{
    AuthMethod, AvatarSource, Host, HostId, Profile, ProfileId, Session, SessionId, SessionStatus,
    SessionTarget,
};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS hosts (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    hostname    TEXT NOT NULL,
    port        INTEGER NOT NULL,
    username    TEXT NOT NULL,
    auth_kind   TEXT NOT NULL,
    key_path    TEXT,
    tags        TEXT NOT NULL,
    group_name  TEXT,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS profile (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    email       TEXT,
    accent      TEXT NOT NULL,
    avatar_kind TEXT NOT NULL,
    avatar_value TEXT,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    id               TEXT PRIMARY KEY,
    target_kind      TEXT NOT NULL,
    host_id          TEXT,
    status           TEXT NOT NULL,
    cwd              TEXT,
    opened_at        TEXT NOT NULL,
    last_activity_at TEXT NOT NULL,
    closed_at        TEXT
);
"#;

/// SQLite adapter implementing the three persistence ports.
pub struct SqliteStore {
    conn: Mutex<Connection>,
}

impl SqliteStore {
    pub fn open(path: &Path) -> Result<Self, RepositoryError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| RepositoryError::new(error.to_string()))?;
        }
        let conn = Connection::open(path).map_err(db_error)?;
        let store = Self { conn: Mutex::new(conn) };
        store.init()?;
        Ok(store)
    }

    pub fn in_memory() -> Result<Self, RepositoryError> {
        let conn = Connection::open_in_memory().map_err(db_error)?;
        let store = Self { conn: Mutex::new(conn) };
        store.init()?;
        Ok(store)
    }

    fn init(&self) -> Result<(), RepositoryError> {
        self.connection()?.execute_batch(SCHEMA).map_err(db_error)
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>, RepositoryError> {
        self.conn.lock().map_err(|_| RepositoryError::new("conexión SQLite bloqueada"))
    }
}

impl HostRepository for SqliteStore {
    fn save(&self, host: &Host) -> Result<(), RepositoryError> {
        let (auth_kind, key_path) = match host.auth() {
            AuthMethod::Agent => ("agent", None),
            AuthMethod::Password => ("password", None),
            AuthMethod::PrivateKey { path } => ("private_key", Some(path.clone())),
        };
        let tags = serde_json::to_string(&host.tags().collect::<Vec<_>>())
            .map_err(|error| RepositoryError::new(error.to_string()))?;

        self.connection()?
            .execute(
                "INSERT INTO hosts
                 (id, name, hostname, port, username, auth_kind, key_path, tags, group_name, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    hostname = excluded.hostname,
                    port = excluded.port,
                    username = excluded.username,
                    auth_kind = excluded.auth_kind,
                    key_path = excluded.key_path,
                    tags = excluded.tags,
                    group_name = excluded.group_name,
                    updated_at = excluded.updated_at",
                params![
                    host.id().to_string(),
                    host.name(),
                    host.hostname(),
                    i64::from(host.port()),
                    host.username(),
                    auth_kind,
                    key_path,
                    tags,
                    host.group(),
                    host.created_at().to_rfc3339(),
                    host.updated_at().to_rfc3339(),
                ],
            )
            .map_err(db_error)?;
        Ok(())
    }

    fn find_by_id(&self, id: HostId) -> Result<Option<Host>, RepositoryError> {
        let raw = self
            .connection()?
            .query_row(
                "SELECT id, name, hostname, port, username, auth_kind, key_path, tags, group_name, created_at, updated_at
                 FROM hosts WHERE id = ?1",
                params![id.to_string()],
                RawHost::from_row,
            )
            .optional()
            .map_err(db_error)?;
        raw.map(RawHost::into_host).transpose()
    }

    fn list(&self) -> Result<Vec<Host>, RepositoryError> {
        let conn = self.connection()?;
        let mut statement = conn
            .prepare(
                "SELECT id, name, hostname, port, username, auth_kind, key_path, tags, group_name, created_at, updated_at
                 FROM hosts ORDER BY name COLLATE NOCASE ASC",
            )
            .map_err(db_error)?;
        let rows = statement
            .query_map([], RawHost::from_row)
            .map_err(db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_error)?;
        rows.into_iter().map(RawHost::into_host).collect()
    }

    fn delete(&self, id: HostId) -> Result<(), RepositoryError> {
        self.connection()?
            .execute("DELETE FROM hosts WHERE id = ?1", params![id.to_string()])
            .map_err(db_error)?;
        Ok(())
    }
}

impl ProfileRepository for SqliteStore {
    fn save(&self, profile: &Profile) -> Result<(), RepositoryError> {
        let (avatar_kind, avatar_value) = match profile.avatar() {
            AvatarSource::Gravatar { hash } => ("gravatar", Some(hash.clone())),
            AvatarSource::Initials => ("initials", None),
            AvatarSource::LocalFile { path } => ("local_file", Some(path.clone())),
        };
        let mut conn = self.connection()?;
        let transaction = conn.transaction().map_err(db_error)?;
        transaction.execute("DELETE FROM profile", []).map_err(db_error)?;
        transaction
            .execute(
                "INSERT INTO profile (id, name, email, accent, avatar_kind, avatar_value, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    profile.id().to_string(),
                    profile.name(),
                    profile.email(),
                    profile.accent().to_hex(),
                    avatar_kind,
                    avatar_value,
                    profile.created_at().to_rfc3339(),
                    profile.updated_at().to_rfc3339(),
                ],
            )
            .map_err(db_error)?;
        transaction.commit().map_err(db_error)?;
        Ok(())
    }

    fn find(&self) -> Result<Option<Profile>, RepositoryError> {
        let raw = self
            .connection()?
            .query_row(
                "SELECT id, name, email, accent, avatar_kind, avatar_value, created_at, updated_at
                 FROM profile LIMIT 1",
                [],
                RawProfile::from_row,
            )
            .optional()
            .map_err(db_error)?;
        raw.map(RawProfile::into_profile).transpose()
    }
}

impl SessionRepository for SqliteStore {
    fn save(&self, session: &Session) -> Result<(), RepositoryError> {
        let (target_kind, host_id) = match session.target() {
            SessionTarget::Local => ("local", None),
            SessionTarget::Remote { host_id } => ("remote", Some(host_id.to_string())),
        };
        let status = status_name(session.status());
        self.connection()?
            .execute(
                "INSERT INTO sessions
                 (id, target_kind, host_id, status, cwd, opened_at, last_activity_at, closed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET
                    status = excluded.status,
                    cwd = excluded.cwd,
                    last_activity_at = excluded.last_activity_at,
                    closed_at = excluded.closed_at",
                params![
                    session.id().to_string(),
                    target_kind,
                    host_id,
                    status,
                    session.cwd(),
                    session.opened_at().to_rfc3339(),
                    session.last_activity_at().to_rfc3339(),
                    session.closed_at().map(|time| time.to_rfc3339()),
                ],
            )
            .map_err(db_error)?;
        Ok(())
    }

    fn find(&self, id: SessionId) -> Result<Option<Session>, RepositoryError> {
        let raw = self
            .connection()?
            .query_row(
                "SELECT id, target_kind, host_id, status, cwd, opened_at, last_activity_at, closed_at
                 FROM sessions WHERE id = ?1",
                params![id.to_string()],
                RawSession::from_row,
            )
            .optional()
            .map_err(db_error)?;
        raw.map(RawSession::into_session).transpose()
    }

    fn list(&self) -> Result<Vec<Session>, RepositoryError> {
        let conn = self.connection()?;
        let mut statement = conn
            .prepare(
                "SELECT id, target_kind, host_id, status, cwd, opened_at, last_activity_at, closed_at
                 FROM sessions ORDER BY opened_at DESC",
            )
            .map_err(db_error)?;
        let rows = statement
            .query_map([], RawSession::from_row)
            .map_err(db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_error)?;
        rows.into_iter().map(RawSession::into_session).collect()
    }

    fn remove(&self, id: SessionId) -> Result<(), RepositoryError> {
        self.connection()?
            .execute("DELETE FROM sessions WHERE id = ?1", params![id.to_string()])
            .map_err(db_error)?;
        Ok(())
    }
}

fn db_error(error: rusqlite::Error) -> RepositoryError {
    RepositoryError::new(error.to_string())
}

fn parse_time(raw: &str) -> Result<DateTime<Utc>, RepositoryError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|error| RepositoryError::new(format!("timestamp inválido {raw:?}: {error}")))
}

const fn status_name(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::Connecting => "connecting",
        SessionStatus::Connected => "connected",
        SessionStatus::Closed => "closed",
        SessionStatus::Failed => "failed",
    }
}

fn status_from_name(raw: &str) -> Result<SessionStatus, RepositoryError> {
    match raw {
        "connecting" => Ok(SessionStatus::Connecting),
        "connected" => Ok(SessionStatus::Connected),
        "closed" => Ok(SessionStatus::Closed),
        "failed" => Ok(SessionStatus::Failed),
        other => Err(RepositoryError::new(format!("estado inválido {other:?}"))),
    }
}

// ---------------------------------------------------------------------------
// Row mapping
// ---------------------------------------------------------------------------

struct RawHost {
    id: String,
    name: String,
    hostname: String,
    port: u16,
    username: String,
    auth_kind: String,
    key_path: Option<String>,
    tags: String,
    group_name: Option<String>,
    created_at: String,
    updated_at: String,
}

impl RawHost {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            hostname: row.get(2)?,
            port: row.get(3)?,
            username: row.get(4)?,
            auth_kind: row.get(5)?,
            key_path: row.get(6)?,
            tags: row.get(7)?,
            group_name: row.get(8)?,
            created_at: row.get(9)?,
            updated_at: row.get(10)?,
        })
    }

    fn into_host(self) -> Result<Host, RepositoryError> {
        let auth = match self.auth_kind.as_str() {
            "agent" => AuthMethod::Agent,
            "password" => AuthMethod::Password,
            "private_key" => AuthMethod::PrivateKey {
                path: self
                    .key_path
                    .ok_or_else(|| RepositoryError::new("clave privada sin ruta"))?,
            },
            other => {
                return Err(RepositoryError::new(format!(
                    "método de autenticación inválido {other:?}"
                )));
            }
        };
        let tags: Vec<String> = serde_json::from_str(&self.tags)
            .map_err(|error| RepositoryError::new(format!("tags inválidos: {error}")))?;
        Host::restore(
            HostId::from_str(&self.id).map_err(|error| RepositoryError::new(error.to_string()))?,
            self.name,
            self.hostname,
            self.port,
            self.username,
            auth,
            tags,
            self.group_name,
            parse_time(&self.created_at)?,
            parse_time(&self.updated_at)?,
        )
        .map_err(|error| RepositoryError::new(error.to_string()))
    }
}

struct RawProfile {
    id: String,
    name: String,
    email: Option<String>,
    accent: String,
    avatar_kind: String,
    avatar_value: Option<String>,
    created_at: String,
    updated_at: String,
}

impl RawProfile {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            email: row.get(2)?,
            accent: row.get(3)?,
            avatar_kind: row.get(4)?,
            avatar_value: row.get(5)?,
            created_at: row.get(6)?,
            updated_at: row.get(7)?,
        })
    }

    fn into_profile(self) -> Result<Profile, RepositoryError> {
        let avatar = match self.avatar_kind.as_str() {
            "gravatar" => AvatarSource::Gravatar {
                hash: self
                    .avatar_value
                    .ok_or_else(|| RepositoryError::new("avatar gravatar sin hash"))?,
            },
            "initials" => AvatarSource::Initials,
            "local_file" => AvatarSource::LocalFile {
                path: self
                    .avatar_value
                    .ok_or_else(|| RepositoryError::new("avatar local sin ruta"))?,
            },
            other => {
                return Err(RepositoryError::new(format!("tipo de avatar inválido {other:?}")));
            }
        };
        Profile::restore(
            ProfileId::from_str(&self.id)
                .map_err(|_| RepositoryError::new("id de perfil inválido"))?,
            self.name,
            self.email,
            &self.accent,
            avatar,
            parse_time(&self.created_at)?,
            parse_time(&self.updated_at)?,
        )
        .map_err(|error| RepositoryError::new(error.to_string()))
    }
}

struct RawSession {
    id: String,
    target_kind: String,
    host_id: Option<String>,
    status: String,
    cwd: Option<String>,
    opened_at: String,
    last_activity_at: String,
    closed_at: Option<String>,
}

impl RawSession {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            target_kind: row.get(1)?,
            host_id: row.get(2)?,
            status: row.get(3)?,
            cwd: row.get(4)?,
            opened_at: row.get(5)?,
            last_activity_at: row.get(6)?,
            closed_at: row.get(7)?,
        })
    }

    fn into_session(self) -> Result<Session, RepositoryError> {
        let target = match self.target_kind.as_str() {
            "local" => SessionTarget::Local,
            "remote" => SessionTarget::Remote {
                host_id: HostId::from_str(
                    self.host_id
                        .as_deref()
                        .ok_or_else(|| RepositoryError::new("sesión remota sin host"))?,
                )
                .map_err(|error| RepositoryError::new(error.to_string()))?,
            },
            other => {
                return Err(RepositoryError::new(format!("tipo de sesión inválido {other:?}")));
            }
        };
        Ok(Session::restore(
            SessionId::from_str(&self.id)
                .map_err(|error| RepositoryError::new(error.to_string()))?,
            target,
            status_from_name(&self.status)?,
            self.cwd,
            parse_time(&self.opened_at)?,
            parse_time(&self.last_activity_at)?,
            self.closed_at.as_deref().map(parse_time).transpose()?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arka_domain::{HostUpdate, NewHost};

    fn store() -> SqliteStore {
        SqliteStore::in_memory().unwrap()
    }

    fn host() -> Host {
        Host::create(
            HostId::new(),
            NewHost {
                name: "Prod".into(),
                hostname: "prod.example.com".into(),
                port: Some(2222),
                username: "deploy".into(),
                auth: AuthMethod::PrivateKey { path: "~/.ssh/id_ed25519".into() },
                tags: vec!["prod".into(), "web".into()],
                group: Some("AWS".into()),
            },
            Utc::now(),
        )
        .unwrap()
    }

    #[test]
    fn host_roundtrips() {
        let store = store();
        let mut host = host();
        HostRepository::save(&store, &host).unwrap();

        let loaded = HostRepository::find_by_id(&store, host.id()).unwrap().unwrap();
        assert_eq!(loaded.id(), host.id());
        assert_eq!(loaded.name(), "Prod");
        assert_eq!(loaded.auth(), host.auth());
        assert_eq!(loaded.tags().collect::<Vec<_>>(), vec!["prod", "web"]);
        assert_eq!(loaded.group(), Some("AWS"));

        host.apply_update(
            HostUpdate {
                name: "Prod 2".into(),
                hostname: "prod2.example.com".into(),
                port: 22,
                username: "root".into(),
                auth: AuthMethod::Agent,
                tags: vec![],
                group: None,
            },
            Utc::now(),
        )
        .unwrap();
        HostRepository::save(&store, &host).unwrap();
        let updated = HostRepository::find_by_id(&store, host.id()).unwrap().unwrap();
        assert_eq!(updated.name(), "Prod 2");
        assert_eq!(updated.auth(), &AuthMethod::Agent);
        assert_eq!(updated.group(), None);
    }

    #[test]
    fn host_list_is_sorted_and_deletable() {
        let store = store();
        let mut a = host();
        a.rename("Zeta", Utc::now()).unwrap();
        let mut b = host();
        b.rename("Alfa", Utc::now()).unwrap();
        HostRepository::save(&store, &a).unwrap();
        HostRepository::save(&store, &b).unwrap();

        let list = HostRepository::list(&store).unwrap();
        assert_eq!(list[0].name(), "Alfa");
        assert_eq!(list[1].name(), "Zeta");

        HostRepository::delete(&store, a.id()).unwrap();
        assert_eq!(HostRepository::list(&store).unwrap().len(), 1);
        assert!(HostRepository::find_by_id(&store, a.id()).unwrap().is_none());
    }

    #[test]
    fn profile_roundtrips_and_replaces_previous_row() {
        let store = store();
        let profile = Profile::new(
            ProfileId::new(),
            "José Alba",
            Some("jose@example.com".into()),
            Some("#2dd4bf".into()),
            Utc::now(),
        )
        .unwrap();
        ProfileRepository::save(&store, &profile).unwrap();

        let loaded = ProfileRepository::find(&store).unwrap().unwrap();
        assert_eq!(loaded.name(), "José Alba");
        assert_eq!(loaded.email(), Some("jose@example.com"));
        assert!(matches!(loaded.avatar(), AvatarSource::Gravatar { .. }));
        assert_eq!(loaded.accent().to_hex(), "#2dd4bf");

        let second =
            Profile::new(ProfileId::new(), "Otra", None, Some("#f97316".into()), Utc::now())
                .unwrap();
        ProfileRepository::save(&store, &second).unwrap();
        assert_eq!(ProfileRepository::find(&store).unwrap().unwrap().id(), second.id());
    }

    #[test]
    fn session_roundtrips() {
        let store = store();
        let mut session = Session::open(SessionId::new(), SessionTarget::Local, Utc::now());
        SessionRepository::save(&store, &session).unwrap();
        let loaded = SessionRepository::find(&store, session.id()).unwrap().unwrap();
        assert_eq!(loaded.status(), SessionStatus::Connecting);

        session.set_cwd("/home/josalba/github/Arka-ssh", Utc::now());
        session.mark_connected(Utc::now());
        SessionRepository::save(&store, &session).unwrap();
        let loaded = SessionRepository::find(&store, session.id()).unwrap().unwrap();
        assert_eq!(loaded.status(), SessionStatus::Connected);
        assert_eq!(loaded.cwd(), Some("/home/josalba/github/Arka-ssh"));

        let remote = Session::open(
            SessionId::new(),
            SessionTarget::Remote { host_id: host().id() },
            Utc::now(),
        );
        SessionRepository::save(&store, &remote).unwrap();
        assert_eq!(SessionRepository::list(&store).unwrap().len(), 2);
    }
}

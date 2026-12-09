use std::{
    path::{Path, PathBuf},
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

const PRAGMAS: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
"#;

/// Ordered schema migrations. `MIGRATIONS[n - 1]` upgrades the database from
/// version `n - 1` to version `n`. Append a new script to add a version; keep
/// the existing entries untouched so older files can still be upgraded.
const MIGRATIONS: &[&str] = &[
    r#"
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
"#,
    r#"
ALTER TABLE hosts ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0;
"#,
];

/// Schema version this build of Arka writes and understands.
const CURRENT_SCHEMA_VERSION: u32 = 2;

/// SQLite adapter implementing the three persistence ports.
pub struct SqliteStore {
    conn: Mutex<Connection>,
    recovered_from: Option<PathBuf>,
}

impl SqliteStore {
    pub fn open(path: &Path) -> Result<Self, RepositoryError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| RepositoryError::new(error.to_string()))?;
        }
        match Self::build(path, None) {
            Ok(store) => Ok(store),
            Err(failure) if failure.corrupt => Self::recover(path, failure.error),
            Err(failure) => Err(failure.error),
        }
    }

    pub fn in_memory() -> Result<Self, RepositoryError> {
        let conn = Connection::open_in_memory().map_err(db_error)?;
        let store = Self { conn: Mutex::new(conn), recovered_from: None };
        store.init().map_err(OpenFailure::into_error)?;
        Ok(store)
    }

    /// Path of the backup moved aside during a corruption recovery, if any.
    /// `None` for a normal open.
    #[must_use]
    pub fn recovered_from(&self) -> Option<&Path> {
        self.recovered_from.as_deref()
    }

    fn build(path: &Path, recovered_from: Option<PathBuf>) -> Result<Self, OpenFailure> {
        let conn = Connection::open(path).map_err(OpenFailure::from_rusqlite)?;
        let store = Self { conn: Mutex::new(conn), recovered_from };
        // The database may contain host metadata and secrets references, so it
        // is only readable by the owner.
        restrict_permissions(path, 0o600).map_err(OpenFailure::other)?;
        store.init()?;
        // WAL mode creates `<db>-wal` and `<db>-shm`; harden them when SQLite
        // materialised them during schema setup.
        for suffix in ["-wal", "-shm"] {
            let sidecar = sidecar_path(path, suffix);
            if sidecar.exists() {
                restrict_permissions(&sidecar, 0o600).map_err(OpenFailure::other)?;
            }
        }
        Ok(store)
    }

    /// Moves the corrupt database and its sidecars aside, then creates a fresh
    /// database at the original path. The failed connection is already dropped
    /// before this runs, so the files can be renamed.
    fn recover(path: &Path, cause: RepositoryError) -> Result<Self, RepositoryError> {
        let backup = unique_backup_path(path)?;
        std::fs::rename(path, &backup).map_err(|error| {
            RepositoryError::new(format!(
                "no se pudo conservar la base de datos dañada en {}: {error}",
                backup.display()
            ))
        })?;
        for suffix in ["-wal", "-shm"] {
            let sidecar = sidecar_path(path, suffix);
            if sidecar.exists() {
                let destination = sidecar_path(&backup, suffix);
                std::fs::rename(&sidecar, &destination).map_err(|error| {
                    RepositoryError::new(format!(
                        "no se pudo conservar {} en {}: {error}",
                        sidecar.display(),
                        destination.display()
                    ))
                })?;
            }
        }
        eprintln!(
            "Aviso: la base de datos {} no se pudo abrir ({}). Se conservó un respaldo en {} y se \
             creó una base de datos nueva.",
            path.display(),
            cause.0,
            backup.display()
        );
        Self::build(path, Some(backup)).map_err(OpenFailure::into_error)
    }

    fn init(&self) -> Result<(), OpenFailure> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OpenFailure::other(RepositoryError::new("conexión SQLite bloqueada")))?;
        conn.execute_batch(PRAGMAS).map_err(OpenFailure::from_rusqlite)?;
        migrate(&conn)
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>, RepositoryError> {
        self.conn.lock().map_err(|_| RepositoryError::new("conexión SQLite bloqueada"))
    }
}

/// Open-time error tagged with whether it signals corruption that recovery can
/// repair by moving the file aside.
struct OpenFailure {
    error: RepositoryError,
    corrupt: bool,
}

impl OpenFailure {
    fn from_rusqlite(error: rusqlite::Error) -> Self {
        let corrupt = matches!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
        ) || error.to_string().contains("file is not a database");
        Self { error: RepositoryError::new(error.to_string()), corrupt }
    }

    fn other(error: RepositoryError) -> Self {
        Self { error, corrupt: false }
    }

    fn into_error(self) -> RepositoryError {
        self.error
    }
}

/// Brings the database schema up to [`CURRENT_SCHEMA_VERSION`].
///
/// Databases written by older builds have `user_version = 0` but already
/// contain the tables; the first migration only runs `CREATE TABLE IF NOT
/// EXISTS`, so their rows are preserved. A file from a newer build is refused
/// instead of being silently downgraded.
fn migrate(conn: &Connection) -> Result<(), OpenFailure> {
    let version: u32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(OpenFailure::from_rusqlite)?;

    if version > CURRENT_SCHEMA_VERSION {
        return Err(OpenFailure::other(RepositoryError::new(format!(
            "la base de datos usa la versión de esquema {version}, más reciente que la soportada \
             ({CURRENT_SCHEMA_VERSION}); actualiza Arka para abrirla"
        ))));
    }

    let mut current = version;
    while current < CURRENT_SCHEMA_VERSION {
        let target = current + 1;
        let script = MIGRATIONS.get(target as usize - 1).ok_or_else(|| {
            OpenFailure::other(RepositoryError::new(format!(
                "falta la migración de esquema a la versión {target}"
            )))
        })?;
        conn.execute_batch(script).map_err(OpenFailure::from_rusqlite)?;
        current = target;
    }

    if current != version {
        conn.execute_batch(&format!("PRAGMA user_version = {current}"))
            .map_err(OpenFailure::from_rusqlite)?;
    }
    Ok(())
}

/// Appends a SQLite sidecar suffix (`-wal`, `-shm`) to the database path.
fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    with_suffix(path, suffix)
}

/// Appends a raw suffix to a path without touching its extension.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Picks a free backup path of the form `<db>.corrupt-<unix-seconds>`,
/// disambiguating with `-<n>` when a previous backup is already there.
fn unique_backup_path(path: &Path) -> Result<PathBuf, RepositoryError> {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let base = with_suffix(path, &format!(".corrupt-{seconds}"));
    if !backup_taken(&base) {
        return Ok(base);
    }
    for attempt in 1..=999u32 {
        let candidate = with_suffix(&base, &format!("-{attempt}"));
        if !backup_taken(&candidate) {
            return Ok(candidate);
        }
    }
    Err(RepositoryError::new("no se encontró un nombre libre para el respaldo de la base de datos"))
}

/// Whether a backup path (or any of its sidecars) is already in use.
fn backup_taken(path: &Path) -> bool {
    path.exists() || sidecar_path(path, "-wal").exists() || sidecar_path(path, "-shm").exists()
}

/// Restricts a file to owner-only access on Unix. A no-op elsewhere.
fn restrict_permissions(path: &Path, mode: u32) -> Result<(), RepositoryError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(|error| {
            RepositoryError::new(format!(
                "no se pudieron ajustar los permisos de {}: {error}",
                path.display()
            ))
        })?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
    Ok(())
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
                 (id, name, hostname, port, username, auth_kind, key_path, tags, group_name, favorite, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    hostname = excluded.hostname,
                    port = excluded.port,
                    username = excluded.username,
                    auth_kind = excluded.auth_kind,
                    key_path = excluded.key_path,
                    tags = excluded.tags,
                    group_name = excluded.group_name,
                    favorite = excluded.favorite,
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
                    i64::from(host.is_favorite()),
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
                "SELECT id, name, hostname, port, username, auth_kind, key_path, tags, group_name, created_at, updated_at, favorite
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
                "SELECT id, name, hostname, port, username, auth_kind, key_path, tags, group_name, created_at, updated_at, favorite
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
    favorite: bool,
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
            favorite: row.get(11)?,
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
            self.favorite,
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
    fn favorite_flag_roundtrips() {
        let store = store();
        let mut host = host();
        HostRepository::save(&store, &host).unwrap();
        assert!(
            !HostRepository::find_by_id(&store, host.id()).unwrap().unwrap().is_favorite(),
            "por defecto un host guardado no es favorito"
        );

        host.set_favorite(true, Utc::now());
        HostRepository::save(&store, &host).unwrap();
        assert!(
            HostRepository::find_by_id(&store, host.id()).unwrap().unwrap().is_favorite(),
            "el flag favorito debe persistir"
        );

        host.set_favorite(false, Utc::now());
        HostRepository::save(&store, &host).unwrap();
        assert!(!HostRepository::find_by_id(&store, host.id()).unwrap().unwrap().is_favorite());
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

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("arka-sqlite-{name}-{}.db", std::process::id()))
    }

    fn sidecar(path: &Path, suffix: &str) -> PathBuf {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    }

    fn cleanup(path: &Path) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(sidecar(path, suffix));
        }
    }

    /// Backups left by recovery that match `path`, excluding their sidecars.
    fn backups_of(path: &Path) -> Vec<PathBuf> {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
        else {
            return Vec::new();
        };
        let prefix = format!("{name}.corrupt-");
        let Ok(entries) = std::fs::read_dir(parent) else {
            return Vec::new();
        };
        entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|candidate| {
                candidate
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&prefix))
            })
            .filter(|candidate| {
                candidate
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_none_or(|n| !n.ends_with("-wal") && !n.ends_with("-shm"))
            })
            .collect()
    }

    fn schema_version(store: &SqliteStore) -> u32 {
        store.connection().unwrap().query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap()
    }

    #[test]
    fn in_memory_reports_current_schema_version() {
        let store = store();
        assert_eq!(schema_version(&store), CURRENT_SCHEMA_VERSION);
    }

    #[test]
    fn temp_file_database_survives_reopen() {
        let path = temp_path("reopen");
        cleanup(&path);
        let host_id;
        {
            let store = SqliteStore::open(&path).unwrap();
            let saved = host();
            host_id = saved.id();
            HostRepository::save(&store, &saved).unwrap();
        }
        {
            let store = SqliteStore::open(&path).unwrap();
            assert_eq!(store.recovered_from(), None);
            assert_eq!(schema_version(&store), CURRENT_SCHEMA_VERSION);
            let loaded = HostRepository::find_by_id(&store, host_id).unwrap().unwrap();
            assert_eq!(loaded.name(), "Prod");
        }
        assert!(backups_of(&path).is_empty());
        cleanup(&path);
    }

    #[test]
    fn recovers_corrupt_database_and_preserves_backup() {
        let path = temp_path("corrupt");
        cleanup(&path);
        let original = b"not a sqlite database";
        std::fs::write(&path, original).unwrap();

        let store = SqliteStore::open(&path).expect("la base de datos debería recuperarse");
        let backup = store.recovered_from().expect("debe registrar el respaldo").to_path_buf();
        assert!(backup.exists(), "el respaldo debe conservarse");
        assert_eq!(std::fs::read(&backup).unwrap(), original);
        assert!(backups_of(&path).contains(&backup));

        // The recovered database is fully usable.
        let saved = host();
        HostRepository::save(&store, &saved).unwrap();
        let loaded = HostRepository::find_by_id(&store, saved.id()).unwrap().unwrap();
        assert_eq!(loaded.name(), "Prod");
        drop(store);

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(sidecar(&backup, suffix));
        }
        cleanup(&path);
    }

    #[test]
    fn rejects_database_from_newer_schema_version() {
        let path = temp_path("future");
        cleanup(&path);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA user_version = 99;").unwrap();
        }
        let Err(error) = SqliteStore::open(&path) else {
            panic!("se esperaba rechazo de una base de datos más nueva");
        };
        assert!(error.to_string().contains("99"), "mensaje inesperado: {error}");
        assert!(
            backups_of(&path).is_empty(),
            "una versión futura no es corrupción: no debe crearse respaldo"
        );
        cleanup(&path);
    }

    #[test]
    fn version_one_database_migrates_to_version_two_preserving_rows() {
        let path = temp_path("v1");
        cleanup(&path);
        let host_id = HostId::new();
        {
            // Database as written by schema v1: no `favorite` column yet.
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATIONS[0]).unwrap();
            conn.execute_batch("PRAGMA user_version = 1;").unwrap();
            conn.execute(
                "INSERT INTO hosts
                 (id, name, hostname, port, username, auth_kind, key_path, tags, group_name, created_at, updated_at)
                 VALUES (?1, 'Legacy', 'legacy.example.com', 22, 'deploy', 'agent', NULL, '[]', NULL, ?2, ?2)",
                params![host_id.to_string(), Utc::now().to_rfc3339()],
            )
            .unwrap();
        }
        {
            let store = SqliteStore::open(&path).unwrap();
            assert_eq!(schema_version(&store), CURRENT_SCHEMA_VERSION);
            let loaded = HostRepository::find_by_id(&store, host_id).unwrap().unwrap();
            assert_eq!(loaded.name(), "Legacy");
            assert!(!loaded.is_favorite(), "las filas migradas no deben ser favoritas");
        }
        cleanup(&path);
    }

    #[test]
    fn legacy_unversioned_database_migrates_without_data_loss() {
        let path = temp_path("legacy");
        cleanup(&path);
        let host_id = HostId::new();
        {
            // Reproduce a database written by the pre-migration code: version 0,
            // only the original tables and `hosts` without the `favorite` column.
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATIONS[0]).unwrap();
            conn.execute_batch("PRAGMA user_version = 0;").unwrap();
            conn.execute(
                "INSERT INTO hosts
                 (id, name, hostname, port, username, auth_kind, key_path, tags, group_name, created_at, updated_at)
                 VALUES (?1, 'Prod', 'prod.example.com', 2222, 'deploy', 'agent', NULL, '[]', NULL, ?2, ?2)",
                params![host_id.to_string(), Utc::now().to_rfc3339()],
            )
            .unwrap();
        }
        {
            let store = SqliteStore::open(&path).unwrap();
            assert_eq!(schema_version(&store), CURRENT_SCHEMA_VERSION);
            let loaded = HostRepository::find_by_id(&store, host_id).unwrap().unwrap();
            assert_eq!(loaded.name(), "Prod");
            assert!(!loaded.is_favorite());
        }
        cleanup(&path);
    }

    #[cfg(unix)]
    #[test]
    fn database_file_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let path = temp_path("perms");
        cleanup(&path);
        {
            let store = SqliteStore::open(&path).unwrap();
            HostRepository::save(&store, &host()).unwrap();

            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "el archivo de base de datos debe ser privado");

            let wal = sidecar(&path, "-wal");
            if wal.exists() {
                let wal_mode = std::fs::metadata(&wal).unwrap().permissions().mode() & 0o777;
                assert_eq!(wal_mode, 0o600, "el archivo WAL debe ser privado");
            }
        }
        cleanup(&path);
    }
}

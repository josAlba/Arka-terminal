use std::{
    io::Read,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Mutex, MutexGuard},
};

use arka_application::{
    HostRepository, ProfileRepository, RepositoryError, SessionRepository, SnippetRepository,
};
use arka_domain::{
    AlertThresholds, AuthMethod, AvatarSource, Host, HostId, Profile, ProfileId, Session,
    SessionId, SessionStatus, SessionTarget, Snippet, SnippetId,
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
enum Migration {
    /// Plain SQL script, applied with `execute_batch`.
    Sql(&'static str),
    /// Rust step that normalizes host/snippet tags and host groups (v4).
    NormalizeTagsAndGroups,
}

const MIGRATION_V1: &str = r#"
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

const MIGRATION_V2: &str = r#"
ALTER TABLE hosts ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0;
"#;

const MIGRATION_V3: &str = r#"
CREATE TABLE IF NOT EXISTS snippets (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    command     TEXT NOT NULL,
    tags        TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
"#;

/// v4 → v5: avatar options for the profile (ARK-402/403/404).
///
/// Existing rows keep working: the local avatar is `NULL` and Gravatar stays
/// enabled, which matches the pre-v5 behaviour.
const MIGRATION_V4: &str = r#"
ALTER TABLE profile ADD COLUMN avatar_local TEXT;
ALTER TABLE profile ADD COLUMN avatar_cache TEXT;
ALTER TABLE profile ADD COLUMN use_gravatar INTEGER NOT NULL DEFAULT 1;
"#;

const MIGRATIONS: &[Migration] = &[
    Migration::Sql(MIGRATION_V1),
    Migration::Sql(MIGRATION_V2),
    Migration::Sql(MIGRATION_V3),
    Migration::NormalizeTagsAndGroups,
    Migration::Sql(MIGRATION_V4),
    Migration::Sql(MIGRATION_V5),
    Migration::Sql(MIGRATION_V6),
    Migration::Sql(MIGRATION_V7),
];

/// v7 → v8: per-host alert thresholds (ARK-310).
const MIGRATION_V7: &str = r#"
ALTER TABLE hosts ADD COLUMN alert_cpu_percent INTEGER NOT NULL DEFAULT 90;
ALTER TABLE hosts ADD COLUMN alert_ram_percent INTEGER NOT NULL DEFAULT 90;
ALTER TABLE hosts ADD COLUMN alert_disk_percent INTEGER NOT NULL DEFAULT 90;
ALTER TABLE hosts ADD COLUMN alert_load_multiplier REAL NOT NULL DEFAULT 1.0;
"#;

/// v6 → v7: exec-only hosts that never open a shell (ARK-313).
const MIGRATION_V6: &str = r#"
ALTER TABLE hosts ADD COLUMN shell_enabled INTEGER NOT NULL DEFAULT 1;
"#;

/// v5 → v6: optional jump host (ProxyJump, ARK-109).
///
/// Existing rows keep working: the column defaults to `NULL`, meaning a direct
/// connection with no bastion.
const MIGRATION_V5: &str = r#"
ALTER TABLE hosts ADD COLUMN jump_host_id TEXT;
"#;

/// Schema version this build of Arka writes and understands.
const CURRENT_SCHEMA_VERSION: u32 = 8;

/// SQLite adapter implementing the three persistence ports.
pub struct SqliteStore {
    conn: Mutex<Connection>,
    recovered_from: Option<PathBuf>,
    /// Active profile id (ARK-405). It is an in-memory selection: the UI
    /// persists the chosen id in `ui-settings.conf` and re-applies it on start.
    active_profile: Mutex<Option<ProfileId>>,
}

impl SqliteStore {
    pub fn open(path: &Path) -> Result<Self, RepositoryError> {
        Self::open_with_passphrase(path, None)
    }

    /// Opens the database encrypted with SQLCipher, applying `PRAGMA key`
    /// before any other statement.
    ///
    /// A wrong passphrase, or a database that is still plaintext, produces a
    /// clear error and **never** moves the file aside: encryption failures are
    /// not corruption and must not destroy or replace user data.
    pub fn open_encrypted(path: &Path, passphrase: &str) -> Result<Self, RepositoryError> {
        Self::open_with_passphrase(path, Some(passphrase))
    }

    fn open_with_passphrase(
        path: &Path,
        passphrase: Option<&str>,
    ) -> Result<Self, RepositoryError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| RepositoryError::new(error.to_string()))?;
        }
        match Self::build(path, None, passphrase) {
            Ok(store) => Ok(store),
            Err(failure) if failure.corrupt => Self::recover(path, failure.error, passphrase),
            Err(failure) => Err(failure.error),
        }
    }

    pub fn in_memory() -> Result<Self, RepositoryError> {
        let conn = Connection::open_in_memory().map_err(db_error)?;
        let store = Self {
            conn: Mutex::new(conn),
            recovered_from: None,
            active_profile: Mutex::new(None),
        };
        store.init(false).map_err(OpenFailure::into_error)?;
        Ok(store)
    }

    /// Path of the backup moved aside during a corruption recovery, if any.
    /// `None` for a normal open.
    #[must_use]
    pub fn recovered_from(&self) -> Option<&Path> {
        self.recovered_from.as_deref()
    }

    fn build(
        path: &Path,
        recovered_from: Option<PathBuf>,
        passphrase: Option<&str>,
    ) -> Result<Self, OpenFailure> {
        // A plaintext database cannot be opened with SQLCipher: refuse before
        // touching a single byte so the original file stays intact.
        if passphrase.is_some() && is_plaintext_database(path) {
            return Err(OpenFailure::other(RepositoryError::new(format!(
                "la base de datos {} está en texto plano y database_encryption está activado; \
                 desactiva el cifrado o migra la base de datos antes de continuar.",
                path.display()
            ))));
        }
        // File databases are copied before any migration changes them. A brand
        // new or empty file, and unreadable (likely corrupt) files, are skipped
        // here: recovery owns the backup for the latter.
        migration_backup(path, passphrase).map_err(OpenFailure::other)?;
        let conn =
            Connection::open(path).map_err(|error| OpenFailure::from_rusqlite(error, false))?;
        if let Some(passphrase) = passphrase {
            apply_key(&conn, passphrase)?;
            // SQLCipher defers key validation until the first read; force it
            // now so a wrong passphrase fails here with a clear message.
            validate_key(&conn)?;
        }
        let encrypted = passphrase.is_some();
        let store =
            Self { conn: Mutex::new(conn), recovered_from, active_profile: Mutex::new(None) };
        // The database may contain host metadata and secrets references, so it
        // is only readable by the owner.
        restrict_permissions(path, 0o600).map_err(OpenFailure::other)?;
        store.init(encrypted)?;
        // WAL mode creates `<db>-wal` and `<db>-shm`; harden them when SQLite
        // materialised them during schema setup.
        for suffix in ["-wal", "-shm"] {
            let sidecar = sidecar_path(path, suffix);
            if sidecar.exists() {
                restrict_permissions(&sidecar, 0o600).map_err(OpenFailure::other)?;
            }
        }
        // Best effort: a busy checkpoint must not prevent startup.
        let _ = store.maintenance();
        Ok(store)
    }

    /// Moves the corrupt database and its sidecars aside, then creates a fresh
    /// database at the original path. The failed connection is already dropped
    /// before this runs, so the files can be renamed.
    fn recover(
        path: &Path,
        cause: RepositoryError,
        passphrase: Option<&str>,
    ) -> Result<Self, RepositoryError> {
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
        Self::build(path, Some(backup), passphrase).map_err(OpenFailure::into_error)
    }

    fn init(&self, encrypted: bool) -> Result<(), OpenFailure> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OpenFailure::other(RepositoryError::new("conexión SQLite bloqueada")))?;
        conn.execute_batch(PRAGMAS)
            .map_err(|error| OpenFailure::from_rusqlite(error, encrypted))?;
        migrate(&conn, encrypted)
    }

    /// Best-effort WAL checkpoint on startup (ARK-704).
    ///
    /// A busy checkpoint is normal when another reader is active; SQLite still
    /// returns a row, so it is not treated as a startup failure.
    pub fn maintenance(&self) -> Result<(), RepositoryError> {
        self.connection()?
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .map_err(db_error)
    }

    /// Deletes closed or failed sessions whose last activity is older than
    /// `days`. `0` keeps history forever. Returns the number of rows removed.
    pub fn apply_retention(&self, days: u32) -> Result<usize, RepositoryError> {
        if days == 0 {
            return Ok(0);
        }
        self.connection()?
            .execute(
                "DELETE FROM sessions
                 WHERE status IN ('closed', 'failed')
                   AND julianday(COALESCE(closed_at, last_activity_at))
                       < julianday('now') - ?1",
                params![f64::from(days)],
            )
            .map_err(db_error)
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>, RepositoryError> {
        self.conn.lock().map_err(|_| RepositoryError::new("conexión SQLite bloqueada"))
    }
}

/// Open-time error tagged with whether it signals corruption that recovery can
/// repair by moving the file aside.
#[derive(Debug)]
struct OpenFailure {
    error: RepositoryError,
    corrupt: bool,
}

impl OpenFailure {
    fn from_rusqlite(error: rusqlite::Error, encrypted: bool) -> Self {
        // An encrypted database reports `NotADatabase` both for a wrong key and
        // for real corruption. Never auto-recover (move aside) in that case:
        // the user must fix the passphrase.
        let corrupt = !encrypted
            && (matches!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
            ) || error.to_string().contains("file is not a database"));
        Self { error: RepositoryError::new(error.to_string()), corrupt }
    }

    fn other(error: RepositoryError) -> Self {
        Self { error, corrupt: false }
    }

    fn into_error(self) -> RepositoryError {
        self.error
    }
}

/// First 16 bytes of an unencrypted SQLite database.
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// Whether the file starts with the plaintext SQLite header.
///
/// A brand-new or empty file is not considered plaintext; a missing file is
/// not either.
fn is_plaintext_database(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    matches!(file.read_exact(&mut header), Ok(()) if &header == SQLITE_HEADER)
}

/// Applies the SQLCipher key as the very first statement on the connection.
fn apply_key(conn: &Connection, passphrase: &str) -> Result<(), OpenFailure> {
    // `pragma_update` quotes and escapes the value, so a passphrase containing
    // quotes cannot break out of the statement.
    conn.pragma_update(None, "key", passphrase).map_err(|error| {
        OpenFailure::other(RepositoryError::new(format!(
            "no se pudo aplicar la clave de cifrado a la base de datos: {error}"
        )))
    })
}

/// Forces SQLCipher to validate the key with a read before trusting it.
fn validate_key(conn: &Connection) -> Result<(), OpenFailure> {
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get::<_, i64>(0))
        .map_or_else(
            |error| {
                Err(OpenFailure::other(RepositoryError::new(format!(
                "no se pudo descifrar la base de datos: la passphrase es incorrecta o el archivo \
                 no está cifrado (detalle: {error})."
            ))))
            },
            |_| Ok(()),
        )
}

/// Brings the database schema up to [`CURRENT_SCHEMA_VERSION`].
///
/// Databases written by older builds have `user_version = 0` but already
/// contain the tables; the first migration only runs `CREATE TABLE IF NOT
/// EXISTS`, so their rows are preserved. A file from a newer build is refused
/// instead of being silently downgraded.
fn migrate(conn: &Connection, encrypted: bool) -> Result<(), OpenFailure> {
    let version: u32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|error| OpenFailure::from_rusqlite(error, encrypted))?;

    if version > CURRENT_SCHEMA_VERSION {
        return Err(OpenFailure::other(RepositoryError::new(format!(
            "la base de datos usa la versión de esquema {version}, más reciente que la soportada \
             ({CURRENT_SCHEMA_VERSION}); actualiza Arka para abrirla"
        ))));
    }

    let mut current = version;
    while current < CURRENT_SCHEMA_VERSION {
        let target = current + 1;
        let migration = MIGRATIONS.get(target as usize - 1).ok_or_else(|| {
            OpenFailure::other(RepositoryError::new(format!(
                "falta la migración de esquema a la versión {target}"
            )))
        })?;
        match migration {
            Migration::Sql(script) => conn
                .execute_batch(script)
                .map_err(|error| OpenFailure::from_rusqlite(error, encrypted))?,
            Migration::NormalizeTagsAndGroups => normalize_tags_and_groups(conn)?,
        }
        current = target;
    }

    if current != version {
        conn.execute_batch(&format!("PRAGMA user_version = {current}"))
            .map_err(|error| OpenFailure::from_rusqlite(error, encrypted))?;
    }
    Ok(())
}

/// Normalizes stored tags and groups (schema v4, ARK-709).
///
/// `tags` accepts both the current JSON array and the legacy comma-separated
/// text. It trims each value, drops a leading `#`, removes empty entries and
/// deduplicates preserving the first occurrence. `group_name` is trimmed and
/// an empty group becomes `NULL`.
fn normalize_tags_and_groups(conn: &Connection) -> Result<(), OpenFailure> {
    for table in ["hosts", "snippets"] {
        let rows: Vec<(String, String)> = {
            let mut statement = conn
                .prepare(&format!("SELECT id, tags FROM {table}"))
                .map_err(|error| OpenFailure::from_rusqlite(error, false))?;
            let rows = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(|error| OpenFailure::from_rusqlite(error, false))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| OpenFailure::from_rusqlite(error, false))?;
            rows
        };
        for (id, raw) in rows {
            let normalized = serde_json::to_string(&normalize_tags(&raw)).map_err(|error| {
                OpenFailure::other(RepositoryError::new(format!(
                    "no se pudieron serializar los tags de {table}: {error}"
                )))
            })?;
            conn.execute(
                &format!("UPDATE {table} SET tags = ?1 WHERE id = ?2"),
                params![normalized, id],
            )
            .map_err(|error| OpenFailure::from_rusqlite(error, false))?;
        }
    }
    conn.execute(
        "UPDATE hosts SET group_name = NULLIF(trim(group_name), '') WHERE group_name IS NOT NULL",
        [],
    )
    .map_err(|error| OpenFailure::from_rusqlite(error, false))?;
    Ok(())
}

/// Parses a stored tags value into a clean, de-duplicated list.
///
/// Accepts a JSON array (`["prod","web"]`) or legacy comma-separated text
/// (`prod, web`). This same parser is used when reading rows, so unmigrated
/// rows keep working.
fn normalize_tags(raw: &str) -> Vec<String> {
    let candidates: Vec<String> = match serde_json::from_str::<Vec<serde_json::Value>>(raw.trim()) {
        Ok(values) => {
            values.into_iter().filter_map(|value| value.as_str().map(str::to_owned)).collect()
        }
        Err(_) => raw.split(',').map(str::to_owned).collect(),
    };
    let mut seen = std::collections::HashSet::new();
    let mut tags = Vec::new();
    for candidate in candidates {
        let tag = candidate.trim().trim_start_matches('#');
        if tag.is_empty() {
            continue;
        }
        if seen.insert(tag.to_owned()) {
            tags.push(tag.to_owned());
        }
    }
    tags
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
    unique_with_suffix(path, &format!(".corrupt-{}", unix_seconds()))
}

/// Picks a free pre-migration backup path of the form
/// `<db>.bak-v<version>-<unix-seconds>`, disambiguating with `-<n>`.
fn unique_migration_backup_path(path: &Path, version: u32) -> Result<PathBuf, RepositoryError> {
    unique_migration_backup_path_at(path, version, unix_seconds())
}

/// [`unique_migration_backup_path`] with an explicit timestamp, so tests can
/// force two migrations into the same second.
fn unique_migration_backup_path_at(
    path: &Path,
    version: u32,
    seconds: u64,
) -> Result<PathBuf, RepositoryError> {
    unique_with_suffix(path, &format!(".bak-v{version}-{seconds}"))
}

/// Appends `suffix` to `path`, adding `-<n>` when the name (or a sidecar) is
/// already taken.
fn unique_with_suffix(path: &Path, suffix: &str) -> Result<PathBuf, RepositoryError> {
    let base = with_suffix(path, suffix);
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

fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// Copies a database and any `-wal`/`-shm` sidecars to `destination` before a
/// migration rewrites the schema. The destination is restricted to the owner.
fn copy_database_files(source: &Path, destination: &Path) -> Result<(), RepositoryError> {
    std::fs::copy(source, destination).map_err(|error| {
        RepositoryError::new(format!(
            "no se pudo respaldar la base de datos {} en {}: {error}",
            source.display(),
            destination.display()
        ))
    })?;
    for suffix in ["-wal", "-shm"] {
        let sidecar = sidecar_path(source, suffix);
        if sidecar.exists() {
            let target = sidecar_path(destination, suffix);
            std::fs::copy(&sidecar, &target).map_err(|error| {
                RepositoryError::new(format!(
                    "no se pudo respaldar {} en {}: {error}",
                    sidecar.display(),
                    target.display()
                ))
            })?;
        }
    }
    restrict_permissions(destination, 0o600)?;
    for suffix in ["-wal", "-shm"] {
        let target = sidecar_path(destination, suffix);
        if target.exists() {
            restrict_permissions(&target, 0o600)?;
        }
    }
    Ok(())
}

/// Reads `PRAGMA user_version` through a short-lived connection. `None` means
/// the file could not be read as a database; the corruption recovery path is
/// responsible for preserving it in that case.
fn read_schema_version(path: &Path, passphrase: Option<&str>) -> Option<u32> {
    let conn = Connection::open(path).ok()?;
    if let Some(passphrase) = passphrase {
        conn.pragma_update(None, "key", passphrase).ok()?;
    }
    conn.query_row("PRAGMA user_version", [], |row| row.get(0)).ok()
}

/// Copies a file database (and its sidecars) before a schema migration, so a
/// failed upgrade can always be rolled back by restoring the backup.
///
/// A missing or zero-length file is a brand new database and needs no backup.
/// An unreadable file is treated as corrupt: recovery moves it aside instead,
/// so no `.bak-v*` file is created and the two backup schemes never collide.
fn migration_backup(
    path: &Path,
    passphrase: Option<&str>,
) -> Result<Option<PathBuf>, RepositoryError> {
    let Ok(metadata) = std::fs::metadata(path) else {
        return Ok(None);
    };
    if metadata.len() == 0 {
        return Ok(None);
    }
    let Some(version) = read_schema_version(path, passphrase) else {
        return Ok(None);
    };
    if version >= CURRENT_SCHEMA_VERSION {
        return Ok(None);
    }
    let backup = unique_migration_backup_path(path, version)?;
    copy_database_files(path, &backup)?;
    eprintln!(
        "Aviso: se creó un respaldo de la base de datos antes de migrar de la versión {version} a \
         {CURRENT_SCHEMA_VERSION} en {}.",
        backup.display()
    );
    Ok(Some(backup))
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
                 (id, name, hostname, port, username, auth_kind, key_path, tags, group_name, favorite, created_at, updated_at, jump_host_id, shell_enabled, alert_cpu_percent, alert_ram_percent, alert_disk_percent, alert_load_multiplier)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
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
                    updated_at = excluded.updated_at,
                    jump_host_id = excluded.jump_host_id,
                    shell_enabled = excluded.shell_enabled,
                    alert_cpu_percent = excluded.alert_cpu_percent,
                    alert_ram_percent = excluded.alert_ram_percent,
                    alert_disk_percent = excluded.alert_disk_percent,
                    alert_load_multiplier = excluded.alert_load_multiplier",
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
                    host.jump_host_id().map(|id| id.to_string()),
                    i64::from(host.shell_enabled()),
                    i64::from(host.alert_thresholds().cpu_percent()),
                    i64::from(host.alert_thresholds().ram_percent()),
                    i64::from(host.alert_thresholds().disk_percent()),
                    f64::from(host.alert_thresholds().load_multiplier()),
                ],
            )
            .map_err(db_error)?;
        Ok(())
    }

    fn find_by_id(&self, id: HostId) -> Result<Option<Host>, RepositoryError> {
        let raw = self
            .connection()?
            .query_row(
                "SELECT id, name, hostname, port, username, auth_kind, key_path, tags, group_name, created_at, updated_at, favorite, jump_host_id, shell_enabled, alert_cpu_percent, alert_ram_percent, alert_disk_percent, alert_load_multiplier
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
                "SELECT id, name, hostname, port, username, auth_kind, key_path, tags, group_name, created_at, updated_at, favorite, jump_host_id, shell_enabled, alert_cpu_percent, alert_ram_percent, alert_disk_percent, alert_load_multiplier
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
        self.connection()?
            .execute(
                "INSERT INTO profile (id, name, email, accent, avatar_kind, avatar_value, avatar_local, avatar_cache, use_gravatar, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    email = excluded.email,
                    accent = excluded.accent,
                    avatar_kind = excluded.avatar_kind,
                    avatar_value = excluded.avatar_value,
                    avatar_local = excluded.avatar_local,
                    avatar_cache = excluded.avatar_cache,
                    use_gravatar = excluded.use_gravatar,
                    updated_at = excluded.updated_at",
                params![
                    profile.id().to_string(),
                    profile.name(),
                    profile.email(),
                    profile.accent().to_hex(),
                    avatar_kind,
                    avatar_value,
                    profile.avatar_local(),
                    profile.avatar_cache(),
                    i64::from(profile.use_gravatar()),
                    profile.created_at().to_rfc3339(),
                    profile.updated_at().to_rfc3339(),
                ],
            )
            .map_err(db_error)?;
        Ok(())
    }

    fn find(&self) -> Result<Option<Profile>, RepositoryError> {
        const COLUMNS: &str = "id, name, email, accent, avatar_kind, avatar_value, avatar_local, avatar_cache, use_gravatar, created_at, updated_at";
        let active = self.active_profile.lock().ok().and_then(|id| *id);
        let selected = match active {
            Some(id) => self
                .connection()?
                .query_row(
                    &format!("SELECT {COLUMNS} FROM profile WHERE id = ?1"),
                    params![id.to_string()],
                    RawProfile::from_row,
                )
                .optional()
                .map_err(db_error)?,
            None => None,
        };
        let raw = match selected {
            Some(raw) => Some(raw),
            None => self
                .connection()?
                .query_row(
                    &format!(
                        "SELECT {COLUMNS} FROM profile ORDER BY created_at ASC, name COLLATE NOCASE ASC LIMIT 1"
                    ),
                    [],
                    RawProfile::from_row,
                )
                .optional()
                .map_err(db_error)?,
        };
        raw.map(RawProfile::into_profile).transpose()
    }

    fn list(&self) -> Result<Vec<Profile>, RepositoryError> {
        let conn = self.connection()?;
        let mut statement = conn
            .prepare(
                "SELECT id, name, email, accent, avatar_kind, avatar_value, avatar_local, avatar_cache, use_gravatar, created_at, updated_at
                 FROM profile ORDER BY created_at ASC, name COLLATE NOCASE ASC",
            )
            .map_err(db_error)?;
        let rows = statement
            .query_map([], RawProfile::from_row)
            .map_err(db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_error)?;
        rows.into_iter().map(RawProfile::into_profile).collect()
    }

    fn delete(&self, id: ProfileId) -> Result<(), RepositoryError> {
        self.connection()?
            .execute("DELETE FROM profile WHERE id = ?1", params![id.to_string()])
            .map_err(db_error)?;
        if self.active_profile.lock().ok().and_then(|active| *active) == Some(id) {
            *self
                .active_profile
                .lock()
                .map_err(|_| RepositoryError::new("selección de perfil bloqueada"))? = None;
        }
        Ok(())
    }

    fn set_active(&self, id: Option<ProfileId>) -> Result<(), RepositoryError> {
        *self
            .active_profile
            .lock()
            .map_err(|_| RepositoryError::new("selección de perfil bloqueada"))? = id;
        Ok(())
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

impl SnippetRepository for SqliteStore {
    fn save(&self, snippet: &Snippet) -> Result<(), RepositoryError> {
        let tags = serde_json::to_string(snippet.tags())
            .map_err(|error| RepositoryError::new(error.to_string()))?;
        self.connection()?
            .execute(
                "INSERT INTO snippets (id, name, command, tags, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    command = excluded.command,
                    tags = excluded.tags,
                    updated_at = excluded.updated_at",
                params![
                    snippet.id().to_string(),
                    snippet.name(),
                    snippet.command(),
                    tags,
                    snippet.created_at().to_rfc3339(),
                    snippet.updated_at().to_rfc3339(),
                ],
            )
            .map_err(db_error)?;
        Ok(())
    }

    fn find_by_id(&self, id: SnippetId) -> Result<Option<Snippet>, RepositoryError> {
        let raw = self
            .connection()?
            .query_row(
                "SELECT id, name, command, tags, created_at, updated_at
                 FROM snippets WHERE id = ?1",
                params![id.to_string()],
                RawSnippet::from_row,
            )
            .optional()
            .map_err(db_error)?;
        raw.map(RawSnippet::into_snippet).transpose()
    }

    fn list(&self) -> Result<Vec<Snippet>, RepositoryError> {
        let conn = self.connection()?;
        let mut statement = conn
            .prepare(
                "SELECT id, name, command, tags, created_at, updated_at
                 FROM snippets ORDER BY name COLLATE NOCASE ASC",
            )
            .map_err(db_error)?;
        let rows = statement
            .query_map([], RawSnippet::from_row)
            .map_err(db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_error)?;
        rows.into_iter().map(RawSnippet::into_snippet).collect()
    }

    fn delete(&self, id: SnippetId) -> Result<(), RepositoryError> {
        self.connection()?
            .execute("DELETE FROM snippets WHERE id = ?1", params![id.to_string()])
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
    jump_host_id: Option<String>,
    shell_enabled: bool,
    alert_cpu_percent: i64,
    alert_ram_percent: i64,
    alert_disk_percent: i64,
    alert_load_multiplier: f64,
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
            jump_host_id: row.get(12)?,
            shell_enabled: row.get(13)?,
            alert_cpu_percent: row.get(14)?,
            alert_ram_percent: row.get(15)?,
            alert_disk_percent: row.get(16)?,
            alert_load_multiplier: row.get(17)?,
        })
    }

    fn alert_thresholds(&self) -> Result<AlertThresholds, RepositoryError> {
        let clamp = |value: i64| u8::try_from(value.clamp(0, 100)).unwrap_or(90);
        AlertThresholds::new(
            clamp(self.alert_cpu_percent),
            clamp(self.alert_ram_percent),
            clamp(self.alert_disk_percent),
            self.alert_load_multiplier as f32,
        )
        .map_err(|error| RepositoryError::new(error.to_string()))
    }

    fn into_host(self) -> Result<Host, RepositoryError> {
        let alert_thresholds = self.alert_thresholds()?;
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
        let tags = normalize_tags(&self.tags);
        let jump_host_id = self
            .jump_host_id
            .as_deref()
            .map(HostId::from_str)
            .transpose()
            .map_err(|error| RepositoryError::new(error.to_string()))?;
        Host::restore(
            HostId::from_str(&self.id).map_err(|error| RepositoryError::new(error.to_string()))?,
            self.name,
            self.hostname,
            self.port,
            self.username,
            auth,
            tags,
            self.group_name,
            jump_host_id,
            self.favorite,
            self.shell_enabled,
            alert_thresholds,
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
    avatar_local: Option<String>,
    avatar_cache: Option<String>,
    use_gravatar: bool,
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
            avatar_local: row.get(6)?,
            avatar_cache: row.get(7)?,
            use_gravatar: row.get(8)?,
            created_at: row.get(9)?,
            updated_at: row.get(10)?,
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
        Profile::restore_with_avatar(
            ProfileId::from_str(&self.id)
                .map_err(|_| RepositoryError::new("id de perfil inválido"))?,
            self.name,
            self.email,
            &self.accent,
            avatar,
            self.avatar_local,
            self.avatar_cache,
            self.use_gravatar,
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

struct RawSnippet {
    id: String,
    name: String,
    command: String,
    tags: String,
    created_at: String,
    updated_at: String,
}

impl RawSnippet {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            command: row.get(2)?,
            tags: row.get(3)?,
            created_at: row.get(4)?,
            updated_at: row.get(5)?,
        })
    }

    fn into_snippet(self) -> Result<Snippet, RepositoryError> {
        let tags = normalize_tags(&self.tags);
        Snippet::restore(
            SnippetId::from_str(&self.id)
                .map_err(|error| RepositoryError::new(error.to_string()))?,
            self.name,
            self.command,
            tags,
            parse_time(&self.created_at)?,
            parse_time(&self.updated_at)?,
        )
        .map_err(|error| RepositoryError::new(error.to_string()))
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
                jump_host_id: None,
                shell_enabled: true,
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
                jump_host_id: None,
                shell_enabled: true,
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
    fn profile_upserts_by_id_and_lists_every_profile() {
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

        // Saving the same id updates the row instead of duplicating it.
        let mut renamed = profile.clone();
        renamed.update("José A.", None, None, Utc::now()).unwrap();
        ProfileRepository::save(&store, &renamed).unwrap();
        let listed = ProfileRepository::list(&store).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name(), "José A.");

        let second =
            Profile::new(ProfileId::new(), "Trabajo", None, Some("#f97316".into()), Utc::now())
                .unwrap();
        ProfileRepository::save(&store, &second).unwrap();
        let listed = ProfileRepository::list(&store).unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().any(|saved| saved.id() == second.id()));
    }

    #[test]
    fn active_profile_is_returned_and_deletion_falls_back_to_the_first() {
        let store = store();
        let first =
            Profile::new(ProfileId::new(), "Personal", None, None, Utc::now()).unwrap();
        let second =
            Profile::new(ProfileId::new(), "Trabajo", None, None, Utc::now()).unwrap();
        ProfileRepository::save(&store, &first).unwrap();
        ProfileRepository::save(&store, &second).unwrap();

        ProfileRepository::set_active(&store, Some(second.id())).unwrap();
        assert_eq!(ProfileRepository::find(&store).unwrap().unwrap().id(), second.id());

        // A dangling selection falls back to the first saved profile.
        ProfileRepository::set_active(&store, Some(ProfileId::new())).unwrap();
        assert!(ProfileRepository::find(&store).unwrap().is_some());

        ProfileRepository::set_active(&store, Some(first.id())).unwrap();
        ProfileRepository::delete(&store, first.id()).unwrap();
        assert_eq!(ProfileRepository::list(&store).unwrap().len(), 1);
        assert_eq!(
            ProfileRepository::find(&store).unwrap().unwrap().id(),
            second.id(),
            "al borrar el perfil activo se elige el primero que queda"
        );
    }

    #[test]
    fn profile_roundtrips_avatar_options_and_privacy() {
        let store = store();
        let mut profile = Profile::new(
            ProfileId::new(),
            "José Alba",
            Some("jose@example.com".into()),
            Some("#0ea5e9".into()),
            Utc::now(),
        )
        .unwrap();
        profile
            .set_local_avatar(
                Some("/home/jose/foto.png".into()),
                Some("/data/avatars/perfil.png".into()),
                Utc::now(),
            )
            .unwrap();
        profile.set_use_gravatar(false, Utc::now());
        ProfileRepository::save(&store, &profile).unwrap();

        let loaded = ProfileRepository::find(&store).unwrap().unwrap();
        assert_eq!(loaded.avatar_local(), Some("/home/jose/foto.png"));
        assert_eq!(loaded.avatar_cache(), Some("/data/avatars/perfil.png"));
        assert!(!loaded.use_gravatar());
        assert_eq!(loaded.gravatar_url(200), None, "Gravatar desactivado no genera URL");
        assert!(matches!(loaded.avatar(), AvatarSource::LocalFile { .. }));
    }

    #[test]
    fn version_four_database_migrates_profile_avatar_columns_with_defaults() {
        let path = temp_path("v4-profile");
        cleanup(&path);
        let profile_id = ProfileId::new();
        {
            // Schema v4: profile exists but has no avatar options yet.
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATION_V1).unwrap();
            conn.execute_batch(MIGRATION_V2).unwrap();
            conn.execute_batch(MIGRATION_V3).unwrap();
            conn.execute_batch("PRAGMA user_version = 4;").unwrap();
            conn.execute(
                "INSERT INTO profile
                 (id, name, email, accent, avatar_kind, avatar_value, created_at, updated_at)
                 VALUES (?1, 'Viejo', 'viejo@example.com', '#2dd4bf', 'gravatar', 'hash', ?2, ?2)",
                params![profile_id.to_string(), Utc::now().to_rfc3339()],
            )
            .unwrap();
        }

        let backups = {
            let store = SqliteStore::open(&path).unwrap();
            assert_eq!(schema_version(&store), CURRENT_SCHEMA_VERSION);

            let loaded = ProfileRepository::find(&store).unwrap().unwrap();
            assert_eq!(loaded.id(), profile_id);
            assert_eq!(loaded.name(), "Viejo");
            assert_eq!(loaded.avatar_local(), None);
            assert_eq!(loaded.avatar_cache(), None);
            assert!(loaded.use_gravatar(), "Gravatar queda activo por defecto");
            migration_backups_of(&path)
        };

        remove_backups(&backups);
        cleanup(&path);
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

    /// Removes backup files (and any sidecars they produced) from a test.
    fn remove_backups(backups: &[PathBuf]) {
        for backup in backups {
            cleanup(backup);
        }
    }

    /// Backups left by recovery that match `path`, excluding their sidecars.
    fn backups_of(path: &Path) -> Vec<PathBuf> {
        backups_with_prefix(path, ".corrupt-")
    }

    /// Pre-migration backups (`<db>.bak-v*`) that match `path`.
    fn migration_backups_of(path: &Path) -> Vec<PathBuf> {
        backups_with_prefix(path, ".bak-v")
    }

    fn backups_with_prefix(path: &Path, marker: &str) -> Vec<PathBuf> {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
        else {
            return Vec::new();
        };
        let prefix = format!("{name}{marker}");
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
    fn wal_maintenance_keeps_data() {
        let path = temp_path("wal");
        cleanup(&path);
        let store = SqliteStore::open(&path).unwrap();
        let saved = host();
        HostRepository::save(&store, &saved).unwrap();
        store.maintenance().expect("checkpoint WAL");
        assert!(HostRepository::find_by_id(&store, saved.id()).unwrap().is_some());
        cleanup(&path);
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
            conn.execute_batch(MIGRATION_V1).unwrap();
            conn.execute_batch("PRAGMA user_version = 1;").unwrap();
            conn.execute(
                "INSERT INTO hosts
                 (id, name, hostname, port, username, auth_kind, key_path, tags, group_name, created_at, updated_at)
                 VALUES (?1, 'Legacy', 'legacy.example.com', 22, 'deploy', 'agent', NULL, '[]', NULL, ?2, ?2)",
                params![host_id.to_string(), Utc::now().to_rfc3339()],
            )
            .unwrap();
        }
        let original_bytes = std::fs::read(&path).unwrap();
        let backups = {
            let store = SqliteStore::open(&path).unwrap();
            assert_eq!(schema_version(&store), CURRENT_SCHEMA_VERSION);
            let loaded = HostRepository::find_by_id(&store, host_id).unwrap().unwrap();
            assert_eq!(loaded.name(), "Legacy");
            assert!(!loaded.is_favorite(), "las filas migradas no deben ser favoritas");
            migration_backups_of(&path)
        };

        assert_eq!(backups.len(), 1, "la migración debe crear exactamente un respaldo");
        let backup = &backups[0];
        let name = backup.file_name().and_then(|n| n.to_str()).unwrap();
        assert!(name.contains(".bak-v1-"), "nombre de respaldo inesperado: {name}");
        assert_eq!(
            std::fs::read(backup).unwrap(),
            original_bytes,
            "el respaldo debe conservar los bytes previos a la migración"
        );

        // The backup itself is the pre-migration database: it still has the row
        // and no `favorite` column.
        {
            let conn = Connection::open(backup).unwrap();
            let name: String = conn
                .query_row(
                    "SELECT name FROM hosts WHERE id = ?1",
                    params![host_id.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(name, "Legacy");
            let has_favorite: bool = conn
                .query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('hosts') WHERE name = 'favorite'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .map(|count| count > 0)
                .unwrap();
            assert!(!has_favorite, "el respaldo debe ser anterior a la migración");
        }

        remove_backups(&backups);
        cleanup(&path);
    }

    #[test]
    fn fresh_database_migrates_without_a_backup() {
        let path = temp_path("fresh");
        cleanup(&path);
        assert!(!path.exists(), "el archivo no debe existir antes de abrir");
        {
            let store = SqliteStore::open(&path).unwrap();
            assert_eq!(schema_version(&store), CURRENT_SCHEMA_VERSION);
            assert_eq!(store.recovered_from(), None);
        }
        assert!(
            migration_backups_of(&path).is_empty(),
            "una base de datos nueva no necesita respaldo"
        );
        cleanup(&path);
    }

    #[test]
    fn migration_backup_names_are_unique_within_the_same_second() {
        let path = temp_path("backup-name");
        cleanup(&path);
        let occupied = with_suffix(&path, ".bak-v1-1234");
        std::fs::write(&occupied, b"occupied").unwrap();

        let first = unique_migration_backup_path_at(&path, 1, 1234).unwrap();
        assert_eq!(first, with_suffix(&path, ".bak-v1-1234-1"));
        std::fs::write(&first, b"occupied").unwrap();

        let second = unique_migration_backup_path_at(&path, 1, 1234).unwrap();
        assert_eq!(second, with_suffix(&path, ".bak-v1-1234-2"));

        for file in [occupied, first, second] {
            let _ = std::fs::remove_file(file);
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
            conn.execute_batch(MIGRATION_V1).unwrap();
            conn.execute_batch("PRAGMA user_version = 0;").unwrap();
            conn.execute(
                "INSERT INTO hosts
                 (id, name, hostname, port, username, auth_kind, key_path, tags, group_name, created_at, updated_at)
                 VALUES (?1, 'Prod', 'prod.example.com', 2222, 'deploy', 'agent', NULL, '[]', NULL, ?2, ?2)",
                params![host_id.to_string(), Utc::now().to_rfc3339()],
            )
            .unwrap();
        }
        let original_bytes = std::fs::read(&path).unwrap();
        let backups = {
            let store = SqliteStore::open(&path).unwrap();
            assert_eq!(schema_version(&store), CURRENT_SCHEMA_VERSION);
            let loaded = HostRepository::find_by_id(&store, host_id).unwrap().unwrap();
            assert_eq!(loaded.name(), "Prod");
            assert!(!loaded.is_favorite());
            migration_backups_of(&path)
        };

        assert_eq!(backups.len(), 1, "una base de datos v0 con tablas debe respaldarse");
        let backup = &backups[0];
        let name = backup.file_name().and_then(|n| n.to_str()).unwrap();
        assert!(name.contains(".bak-v0-"), "nombre de respaldo inesperado: {name}");
        assert_eq!(std::fs::read(backup).unwrap(), original_bytes);

        remove_backups(&backups);
        cleanup(&path);
    }

    fn snippet() -> Snippet {
        Snippet::create(
            SnippetId::new(),
            "Desplegar api",
            "kubectl rollout restart deploy/api",
            vec!["ops".into(), "k8s".into()],
            Utc::now(),
        )
        .unwrap()
    }

    #[test]
    fn snippet_roundtrips_and_updates() {
        let store = store();
        let mut snippet = snippet();
        SnippetRepository::save(&store, &snippet).unwrap();

        let loaded = SnippetRepository::find_by_id(&store, snippet.id()).unwrap().unwrap();
        assert_eq!(loaded.id(), snippet.id());
        assert_eq!(loaded.name(), "Desplegar api");
        assert_eq!(loaded.command(), "kubectl rollout restart deploy/api");
        assert_eq!(loaded.tags(), &["k8s".to_owned(), "ops".to_owned()]);

        snippet
            .apply_update("Ver logs", "kubectl logs -f deploy/api", vec!["logs".into()], Utc::now())
            .unwrap();
        SnippetRepository::save(&store, &snippet).unwrap();
        let updated = SnippetRepository::find_by_id(&store, snippet.id()).unwrap().unwrap();
        assert_eq!(updated.name(), "Ver logs");
        assert_eq!(updated.command(), "kubectl logs -f deploy/api");
        assert_eq!(updated.tags(), &["logs".to_owned()]);
    }

    #[test]
    fn snippet_list_is_sorted_and_deletable() {
        let store = store();
        let mut zeta = snippet();
        zeta.apply_update("Zeta", "pwd", vec![], Utc::now()).unwrap();
        let mut alfa = snippet();
        alfa.apply_update("Alfa", "ls", vec![], Utc::now()).unwrap();
        SnippetRepository::save(&store, &zeta).unwrap();
        SnippetRepository::save(&store, &alfa).unwrap();

        let list = SnippetRepository::list(&store).unwrap();
        assert_eq!(list[0].name(), "Alfa");
        assert_eq!(list[1].name(), "Zeta");

        SnippetRepository::delete(&store, alfa.id()).unwrap();
        assert_eq!(SnippetRepository::list(&store).unwrap().len(), 1);
        assert!(SnippetRepository::find_by_id(&store, alfa.id()).unwrap().is_none());
    }

    #[test]
    fn snippet_survives_reopen_of_a_file_database() {
        let path = temp_path("snippet-reopen");
        cleanup(&path);
        let snippet_id;
        {
            let store = SqliteStore::open(&path).unwrap();
            let saved = snippet();
            snippet_id = saved.id();
            SnippetRepository::save(&store, &saved).unwrap();
        }
        {
            let store = SqliteStore::open(&path).unwrap();
            let loaded = SnippetRepository::find_by_id(&store, snippet_id).unwrap().unwrap();
            assert_eq!(loaded.name(), "Desplegar api");
        }
        cleanup(&path);
    }

    #[test]
    fn version_two_database_migrates_to_current_schema_preserving_hosts() {
        let path = temp_path("v2");
        cleanup(&path);
        let host_id = HostId::new();
        {
            // Database as written by schema v2: hosts (with favorite) and no
            // `snippets` table yet.
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATION_V1).unwrap();
            conn.execute_batch(MIGRATION_V2).unwrap();
            conn.execute_batch("PRAGMA user_version = 2;").unwrap();
            conn.execute(
                "INSERT INTO hosts
                 (id, name, hostname, port, username, auth_kind, key_path, tags, group_name, favorite, created_at, updated_at)
                 VALUES (?1, 'Prod', 'prod.example.com', 22, 'deploy', 'agent', NULL, '[\"prod\"]', NULL, 1, ?2, ?2)",
                params![host_id.to_string(), Utc::now().to_rfc3339()],
            )
            .unwrap();
        }
        let backups = {
            let store = SqliteStore::open(&path).unwrap();
            assert_eq!(schema_version(&store), CURRENT_SCHEMA_VERSION);
            let host = HostRepository::find_by_id(&store, host_id).unwrap().unwrap();
            assert_eq!(host.name(), "Prod");
            assert!(host.is_favorite(), "la migración no debe perder el flag favorito");

            let saved = snippet();
            SnippetRepository::save(&store, &saved).unwrap();
            assert_eq!(
                SnippetRepository::find_by_id(&store, saved.id()).unwrap().unwrap().name(),
                "Desplegar api"
            );
            migration_backups_of(&path)
        };

        assert_eq!(backups.len(), 1, "la migración v2→v3 debe crear un respaldo");
        let name = backups[0].file_name().and_then(|n| n.to_str()).unwrap();
        assert!(name.contains(".bak-v2-"), "nombre de respaldo inesperado: {name}");

        remove_backups(&backups);
        cleanup(&path);
    }

    #[test]
    fn fresh_database_contains_the_snippets_table() {
        let store = store();
        let count: i64 = store
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'snippets'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "una base nueva debe crear la tabla snippets");
        assert!(SnippetRepository::list(&store).unwrap().is_empty());
    }

    #[test]
    fn jump_host_roundtrips_and_defaults_to_none() {
        let store = store();
        let jump = host();
        HostRepository::save(&store, &jump).unwrap();
        let mut target = host();
        target = Host::restore(
            target.id(),
            target.name().to_owned(),
            target.hostname().to_owned(),
            target.port(),
            target.username().to_owned(),
            target.auth().clone(),
            target.tags().map(str::to_owned).collect(),
            target.group().map(str::to_owned),
            Some(jump.id()),
            target.is_favorite(),
            target.shell_enabled(),
            target.alert_thresholds(),
            target.created_at(),
            target.updated_at(),
        )
        .unwrap();
        HostRepository::save(&store, &target).unwrap();

        let loaded = HostRepository::find_by_id(&store, target.id()).unwrap().unwrap();
        assert_eq!(loaded.jump_host_id(), Some(jump.id()));
        let plain = HostRepository::find_by_id(&store, jump.id()).unwrap().unwrap();
        assert_eq!(plain.jump_host_id(), None);
    }

    #[test]
    fn version_five_database_adds_a_null_jump_host() {
        let path = temp_path("v5-jump");
        cleanup(&path);
        let id = HostId::new();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATION_V1).unwrap();
            conn.execute_batch(MIGRATION_V2).unwrap();
            conn.execute_batch(MIGRATION_V3).unwrap();
            conn.execute_batch(MIGRATION_V4).unwrap();
            conn.execute_batch("PRAGMA user_version = 5;").unwrap();
            conn.execute(
                "INSERT INTO hosts
                 (id, name, hostname, port, username, auth_kind, key_path, tags, group_name,
                  favorite, created_at, updated_at)
                 VALUES (?1, 'Viejo', 'old.example.com', 22, 'deploy', 'agent', NULL, '[]', NULL,
                         0, ?2, ?2)",
                params![id.to_string(), Utc::now().to_rfc3339()],
            )
            .unwrap();
        }

        let backups = {
            let store = SqliteStore::open(&path).unwrap();
            assert_eq!(schema_version(&store), CURRENT_SCHEMA_VERSION);
            let loaded = HostRepository::find_by_id(&store, id).unwrap().unwrap();
            assert_eq!(loaded.jump_host_id(), None);
            migration_backups_of(&path)
        };

        remove_backups(&backups);
        cleanup(&path);
    }

    #[test]
    fn alert_thresholds_roundtrip_and_default() {
        let store = store();
        let mut host = host();
        assert_eq!(host.alert_thresholds().cpu_percent(), 90);
        HostRepository::save(&store, &host).unwrap();
        let loaded = HostRepository::find_by_id(&store, host.id()).unwrap().unwrap();
        assert_eq!(loaded.alert_thresholds().cpu_percent(), 90);

        host.set_alert_thresholds(AlertThresholds::new(70, 80, 85, 2.0).unwrap(), Utc::now());
        HostRepository::save(&store, &host).unwrap();
        let loaded = HostRepository::find_by_id(&store, host.id()).unwrap().unwrap();
        assert_eq!(loaded.alert_thresholds().cpu_percent(), 70);
        assert_eq!(loaded.alert_thresholds().disk_percent(), 85);
        assert!((loaded.alert_thresholds().load_multiplier() - 2.0).abs() < f32::EPSILON);
    }

    #[test]
    fn version_seven_database_adds_default_alert_thresholds() {
        let path = temp_path("v7-alerts");
        cleanup(&path);
        let id = HostId::new();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATION_V1).unwrap();
            conn.execute_batch(MIGRATION_V2).unwrap();
            conn.execute_batch(MIGRATION_V3).unwrap();
            conn.execute_batch(MIGRATION_V4).unwrap();
            conn.execute_batch(MIGRATION_V5).unwrap();
            conn.execute_batch(MIGRATION_V6).unwrap();
            conn.execute_batch("PRAGMA user_version = 7;").unwrap();
            conn.execute(
                "INSERT INTO hosts
                 (id, name, hostname, port, username, auth_kind, key_path, tags, group_name,
                  favorite, created_at, updated_at, jump_host_id, shell_enabled)
                 VALUES (?1, 'Viejo', 'old.example.com', 22, 'deploy', 'agent', NULL, '[]', NULL,
                         0, ?2, ?2, NULL, 1)",
                params![id.to_string(), Utc::now().to_rfc3339()],
            )
            .unwrap();
        }

        let backups = {
            let store = SqliteStore::open(&path).unwrap();
            assert_eq!(schema_version(&store), CURRENT_SCHEMA_VERSION);
            let loaded = HostRepository::find_by_id(&store, id).unwrap().unwrap();
            assert_eq!(loaded.alert_thresholds().cpu_percent(), 90);
            assert_eq!(loaded.alert_thresholds().ram_percent(), 90);
            migration_backups_of(&path)
        };

        remove_backups(&backups);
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

    fn insert_session(store: &SqliteStore, id: &str, status: &str, days_ago: i64) {
        let conn = store.connection().unwrap();
        conn.execute(
            "INSERT INTO sessions
                (id, target_kind, host_id, status, cwd, opened_at, last_activity_at, closed_at)
             VALUES (?1, 'local', NULL, ?2, NULL,
                     datetime('now', ?3), datetime('now', ?3), datetime('now', ?3))",
            params![id, status, format!("-{days_ago} days")],
        )
        .unwrap();
    }

    fn session_count(store: &SqliteStore) -> i64 {
        store
            .connection()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn retention_removes_only_old_closed_sessions() {
        let store = store();
        insert_session(&store, "old-closed", "closed", 40);
        insert_session(&store, "old-failed", "failed", 40);
        insert_session(&store, "recent-closed", "closed", 5);
        insert_session(&store, "active", "active", 90);

        let removed = store.apply_retention(30).unwrap();

        assert_eq!(removed, 2, "solo las cerradas/fallidas antiguas se purgan");
        assert_eq!(session_count(&store), 2);
    }

    #[test]
    fn retention_zero_keeps_history_forever() {
        let store = store();
        insert_session(&store, "ancient", "closed", 3650);

        assert_eq!(store.apply_retention(0).unwrap(), 0);
        assert_eq!(session_count(&store), 1);
    }

    #[test]
    fn normalize_tags_accepts_json_and_comma_separated_values() {
        assert_eq!(
            normalize_tags(r##"["prod", " web ", "prod", "", "#ops"]"##),
            vec!["prod".to_owned(), "web".to_owned(), "ops".to_owned()]
        );
        assert_eq!(
            normalize_tags(" prod, web ,prod,,  #ops "),
            vec!["prod".to_owned(), "web".to_owned(), "ops".to_owned()]
        );
        assert!(normalize_tags("").is_empty());
        assert!(normalize_tags("   ,  , ").is_empty());
        assert!(normalize_tags("[]").is_empty());
    }

    #[test]
    fn encrypted_database_roundtrips_with_the_key() {
        let path = temp_path("encrypted");
        cleanup(&path);
        let host_id;
        {
            let store = SqliteStore::open_encrypted(&path, "clave-secreta").unwrap();
            let saved = host();
            host_id = saved.id();
            HostRepository::save(&store, &saved).unwrap();
        }

        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.len() >= 16);
        assert_ne!(
            &bytes[..16],
            SQLITE_HEADER,
            "el archivo no debe tener cabecera SQLite en claro"
        );

        {
            let store = SqliteStore::open_encrypted(&path, "clave-secreta").unwrap();
            let loaded = HostRepository::find_by_id(&store, host_id).unwrap().unwrap();
            assert_eq!(loaded.name(), "Prod");
        }
        cleanup(&path);
    }

    #[test]
    fn wrong_passphrase_fails_without_moving_the_database() {
        let path = temp_path("wrong-key");
        cleanup(&path);
        {
            let store = SqliteStore::open_encrypted(&path, "clave-secreta").unwrap();
            HostRepository::save(&store, &host()).unwrap();
        }

        let Err(error) = SqliteStore::open_encrypted(&path, "clave-incorrecta") else {
            panic!("se esperaba un error con una passphrase incorrecta");
        };
        assert!(
            error.to_string().contains("descifrar") || error.to_string().contains("passphrase"),
            "mensaje inesperado: {error}"
        );
        assert!(backups_of(&path).is_empty(), "una clave incorrecta no es corrupción");
        assert!(migration_backups_of(&path).is_empty());

        // The data is still there with the right key.
        let store = SqliteStore::open_encrypted(&path, "clave-secreta").unwrap();
        assert_eq!(HostRepository::list(&store).unwrap().len(), 1);
        cleanup(&path);
    }

    #[test]
    fn plaintext_database_cannot_be_opened_with_encryption_enabled() {
        let path = temp_path("plaintext-vs-encryption");
        cleanup(&path);
        {
            let store = SqliteStore::open(&path).unwrap();
            HostRepository::save(&store, &host()).unwrap();
        }
        let original = std::fs::read(&path).unwrap();

        let Err(error) = SqliteStore::open_encrypted(&path, "clave-secreta") else {
            panic!("se esperaba un error al cifrar una base de datos en texto plano");
        };
        assert!(error.to_string().contains("texto plano"), "mensaje inesperado: {error}");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            original,
            "los bytes originales no deben cambiar"
        );
        assert!(backups_of(&path).is_empty(), "no debe tratarse como corrupción");

        // The plaintext database keeps working when encryption is disabled.
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(HostRepository::list(&store).unwrap().len(), 1);
        cleanup(&path);
    }

    #[test]
    fn version_three_migration_normalizes_tags_and_groups() {
        let path = temp_path("v3-tags");
        cleanup(&path);
        let host_a = HostId::new();
        let host_b = HostId::new();
        let snippet_id = SnippetId::new();
        let now = Utc::now().to_rfc3339();
        {
            // Database as written by schema v3: comma-separated tags and
            // untrimmed group names.
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATION_V1).unwrap();
            conn.execute_batch(MIGRATION_V2).unwrap();
            conn.execute_batch(MIGRATION_V3).unwrap();
            conn.execute_batch("PRAGMA user_version = 3;").unwrap();
            conn.execute(
                "INSERT INTO hosts
                 (id, name, hostname, port, username, auth_kind, key_path, tags, group_name, favorite, created_at, updated_at)
                 VALUES (?1, 'A', 'a.example.com', 22, 'deploy', 'agent', NULL, ' prod, web ,prod,,  #ops ', '  AWS  ', 0, ?2, ?2)",
                params![host_a.to_string(), now],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO hosts
                 (id, name, hostname, port, username, auth_kind, key_path, tags, group_name, favorite, created_at, updated_at)
                 VALUES (?1, 'B', 'b.example.com', 22, 'deploy', 'agent', NULL, '[]', '   ', 0, ?2, ?2)",
                params![host_b.to_string(), now],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO snippets (id, name, command, tags, created_at, updated_at)
                 VALUES (?1, 'S', 'pwd', ' ops , ops , ,k8s ', ?2, ?2)",
                params![snippet_id.to_string(), now],
            )
            .unwrap();
        }

        let backups = {
            let store = SqliteStore::open(&path).unwrap();
            assert_eq!(schema_version(&store), CURRENT_SCHEMA_VERSION);

            let a = HostRepository::find_by_id(&store, host_a).unwrap().unwrap();
            assert_eq!(a.tags().collect::<Vec<_>>(), vec!["ops", "prod", "web"]);
            assert_eq!(a.group(), Some("AWS"));

            let b = HostRepository::find_by_id(&store, host_b).unwrap().unwrap();
            assert!(b.tags().next().is_none(), "sin tags no debe quedar una lista vacía sucia");
            assert_eq!(b.group(), None, "un grupo en blanco debe quedar en NULL");

            let snippet = SnippetRepository::find_by_id(&store, snippet_id).unwrap().unwrap();
            assert_eq!(snippet.tags(), &["k8s".to_owned(), "ops".to_owned()]);

            let raw: String = store
                .connection()
                .unwrap()
                .query_row(
                    "SELECT tags FROM hosts WHERE id = ?1",
                    params![host_a.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(raw, r#"["prod","web","ops"]"#);

            // Running the normalization again must not change anything.
            let conn = store.connection().unwrap();
            normalize_tags_and_groups(&conn).unwrap();
            let raw_again: String = conn
                .query_row(
                    "SELECT tags FROM hosts WHERE id = ?1",
                    params![host_a.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(raw_again, raw, "la normalización debe ser idempotente");

            migration_backups_of(&path)
        };

        assert_eq!(backups.len(), 1, "la migración v3→v4 debe crear un respaldo");
        let name = backups[0].file_name().and_then(|n| n.to_str()).unwrap();
        assert!(name.contains(".bak-v3-"), "nombre de respaldo inesperado: {name}");

        remove_backups(&backups);
        cleanup(&path);
    }

    #[test]
    fn rows_with_legacy_comma_tags_are_still_read() {
        let store = store();
        let id = HostId::new();
        store
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO hosts
                 (id, name, hostname, port, username, auth_kind, key_path, tags, group_name, favorite, created_at, updated_at)
                 VALUES (?1, 'Old', 'old.example.com', 22, 'deploy', 'agent', NULL, 'uno, dos ,uno', '  Ops ', 0, ?2, ?2)",
                params![id.to_string(), Utc::now().to_rfc3339()],
            )
            .unwrap();

        let host = HostRepository::find_by_id(&store, id).unwrap().unwrap();
        assert_eq!(host.tags().collect::<Vec<_>>(), vec!["dos", "uno"]);
        assert_eq!(host.group(), Some("Ops"), "el dominio recorta el grupo al leerlo");
    }
}

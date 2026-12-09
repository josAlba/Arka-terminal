use std::path::PathBuf;

use directories::ProjectDirs;

/// Root data directory. `ARKA_DATA_DIR` overrides it (handy for tests and
/// portable installs).
#[must_use]
pub fn data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("ARKA_DATA_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    ProjectDirs::from("dev", "arka", "Arka")
        .map(|dirs| dirs.data_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from(".arka"))
}

#[must_use]
pub fn database_path() -> PathBuf {
    data_dir().join("arka.db")
}

#[must_use]
pub fn secrets_path() -> PathBuf {
    data_dir().join("secrets.json")
}

/// Creates the data directory with restrictive permissions on Unix.
pub fn ensure_data_dir() -> std::io::Result<PathBuf> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

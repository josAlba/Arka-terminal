//! SFTP file transfer over the shared `russh` transport (ARK-111).
//!
//! The adapter opens an `sftp` subsystem channel on the same authenticated
//! session the terminal and metrics already own (ADR 0007), so listing or
//! reading a file never performs a second handshake. Each operation opens a
//! short-lived SFTP channel and closes it when done.
//!
//! Paths are validated before they reach the server ([`validate_remote_path`]);
//! reads are bounded by [`clamp_read_limit`] and fail instead of returning a
//! truncated file. Errors keep the Spanish wording used by the rest of the
//! application.

use std::sync::Arc;

use arka_application::{
    clamp_read_limit, validate_remote_path, FileTransfer, FileTransferError, RemoteEntry,
    SshAuthKind, SshConnectionKey, SshManagerError,
};
use arka_domain::{AuthMethod, Host};
use russh_sftp::client::SftpSession;
use tokio::io::AsyncReadExt;

use crate::{ssh::ClientSession, ssh_manager::RusshConnectionManager};

/// Blocking SFTP adapter used by the application port.
pub struct RusshSftpTransfer {
    manager: Arc<RusshConnectionManager>,
}

impl RusshSftpTransfer {
    #[must_use]
    pub fn new(manager: Arc<RusshConnectionManager>) -> Self {
        Self { manager }
    }
}

/// Derives the secret-free transport key from a saved host.
fn connection_key(host: &Host) -> SshConnectionKey {
    let auth_kind = match host.auth() {
        AuthMethod::Password => SshAuthKind::Password,
        AuthMethod::PrivateKey { .. } => SshAuthKind::PrivateKey,
        AuthMethod::Agent => SshAuthKind::Agent,
    };
    SshConnectionKey {
        host_id: host.id(),
        hostname: host.hostname().to_owned(),
        port: host.port(),
        username: host.username().to_owned(),
        auth_kind,
    }
}

/// Opens a fresh `sftp` subsystem channel over the shared session.
async fn open_sftp(session: Arc<ClientSession>) -> Result<SftpSession, SshManagerError> {
    let channel = session.channel_open_session().await.map_err(|error| {
        SshManagerError::ChannelOpen(format!("no se pudo abrir el canal SFTP: {error}"))
    })?;
    channel.request_subsystem(true, "sftp").await.map_err(|error| {
        SshManagerError::ChannelOpen(format!("el servidor rechazó el subsistema SFTP: {error}"))
    })?;
    SftpSession::new(channel.into_stream())
        .await
        .map_err(|error| SshManagerError::Io(format!("no se pudo iniciar la sesión SFTP: {error}")))
}

impl FileTransfer for RusshSftpTransfer {
    fn list(&self, host: &Host, path: &str) -> Result<Vec<RemoteEntry>, FileTransferError> {
        validate_remote_path(path)?;
        let key = connection_key(host);
        let requested = path.to_owned();
        self.manager
            .with_session(&key, move |session| {
                Box::pin(async move {
                    let sftp = open_sftp(session).await?;
                    let mut entries = Vec::new();
                    let mut dir = sftp.read_dir(requested.as_str()).await.map_err(|error| {
                        SshManagerError::Io(format!(
                            "no se pudo leer el directorio remoto: {error}"
                        ))
                    })?;
                    for entry in dir.by_ref() {
                        let metadata = entry.metadata();
                        entries.push(RemoteEntry {
                            name: entry.file_name(),
                            path: entry.path(),
                            is_dir: metadata.is_dir(),
                            size: metadata.len(),
                            modified: metadata.mtime.map(i64::from),
                        });
                    }
                    let _ = sftp.close().await;
                    Ok(entries)
                })
            })
            .map_err(|error| FileTransferError::new(format!("no se pudo listar {path}: {error}")))
    }

    fn read(&self, host: &Host, path: &str, max_bytes: u64) -> Result<Vec<u8>, FileTransferError> {
        validate_remote_path(path)?;
        let limit = clamp_read_limit(max_bytes);
        let key = connection_key(host);
        let requested = path.to_owned();
        self.manager
            .with_session(&key, move |session| {
                Box::pin(async move {
                    let sftp = open_sftp(session).await?;
                    let mut file = sftp.open(requested.as_str()).await.map_err(|error| {
                        SshManagerError::Io(format!("no se pudo abrir el archivo remoto: {error}"))
                    })?;
                    let mut data = Vec::new();
                    {
                        let mut limited = (&mut file).take(limit.saturating_add(1));
                        limited.read_to_end(&mut data).await.map_err(|error| {
                            SshManagerError::Io(format!(
                                "no se pudo leer el archivo remoto: {error}"
                            ))
                        })?;
                    }
                    let _ = file.close().await;
                    let _ = sftp.close().await;
                    if u64::try_from(data.len()).unwrap_or(u64::MAX) > limit {
                        return Err(SshManagerError::Io(format!(
                            "el archivo supera el límite de {limit} bytes"
                        )));
                    }
                    Ok(data)
                })
            })
            .map_err(|error| FileTransferError::new(format!("no se pudo leer {path}: {error}")))
    }

    fn write(&self, host: &Host, path: &str, data: &[u8]) -> Result<(), FileTransferError> {
        validate_remote_path(path)?;
        let key = connection_key(host);
        let requested = path.to_owned();
        let payload = data.to_vec();
        self.manager
            .with_session(&key, move |session| {
                Box::pin(async move {
                    let sftp = open_sftp(session).await?;
                    sftp.write(requested.as_str(), &payload).await.map_err(|error| {
                        SshManagerError::Io(format!(
                            "no se pudo escribir el archivo remoto: {error}"
                        ))
                    })?;
                    let _ = sftp.close().await;
                    Ok(())
                })
            })
            .map_err(|error| FileTransferError::new(format!("no se pudo escribir {path}: {error}")))
    }

    fn mkdir(&self, host: &Host, path: &str) -> Result<(), FileTransferError> {
        validate_remote_path(path)?;
        let key = connection_key(host);
        let requested = path.to_owned();
        self.manager
            .with_session(&key, move |session| {
                Box::pin(async move {
                    let sftp = open_sftp(session).await?;
                    sftp.create_dir(requested.as_str()).await.map_err(|error| {
                        SshManagerError::Io(format!(
                            "no se pudo crear el directorio remoto: {error}"
                        ))
                    })?;
                    let _ = sftp.close().await;
                    Ok(())
                })
            })
            .map_err(|error| FileTransferError::new(format!("no se pudo crear {path}: {error}")))
    }

    fn rename(&self, host: &Host, from: &str, to: &str) -> Result<(), FileTransferError> {
        validate_remote_path(from)?;
        validate_remote_path(to)?;
        let key = connection_key(host);
        let old_path = from.to_owned();
        let new_path = to.to_owned();
        self.manager
            .with_session(&key, move |session| {
                Box::pin(async move {
                    let sftp = open_sftp(session).await?;
                    sftp.rename(old_path.as_str(), new_path.as_str()).await.map_err(|error| {
                        SshManagerError::Io(format!(
                            "no se pudo renombrar el archivo remoto: {error}"
                        ))
                    })?;
                    let _ = sftp.close().await;
                    Ok(())
                })
            })
            .map_err(|error| {
                FileTransferError::new(format!("no se pudo renombrar {from} a {to}: {error}"))
            })
    }

    fn delete(&self, host: &Host, path: &str, is_dir: bool) -> Result<(), FileTransferError> {
        validate_remote_path(path)?;
        let key = connection_key(host);
        let requested = path.to_owned();
        self.manager
            .with_session(&key, move |session| {
                Box::pin(async move {
                    let sftp = open_sftp(session).await?;
                    let result = if is_dir {
                        sftp.remove_dir(requested.as_str()).await
                    } else {
                        sftp.remove_file(requested.as_str()).await
                    };
                    result.map_err(|error| {
                        SshManagerError::Io(format!(
                            "no se pudo eliminar el elemento remoto: {error}"
                        ))
                    })?;
                    let _ = sftp.close().await;
                    Ok(())
                })
            })
            .map_err(|error| FileTransferError::new(format!("no se pudo eliminar {path}: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use arka_application::MAX_FILE_READ_LIMIT;
    use arka_domain::{Host, HostId, NewHost};
    use chrono::Utc;

    use super::*;

    fn make_host(auth: AuthMethod) -> Host {
        Host::create(
            HostId::new(),
            NewHost {
                name: "Servidor de pruebas".to_string(),
                hostname: "srv.example.com".to_string(),
                port: Some(2222),
                username: "deploy".to_string(),
                auth,
                tags: vec![],
                group: None,
                jump_host_id: None,
                shell_enabled: true,
            },
            Utc::now(),
        )
        .expect("host de prueba válido")
    }

    #[test]
    fn connection_key_maps_the_endpoint_and_auth_kind() {
        let host = make_host(AuthMethod::Agent);
        let key = connection_key(&host);

        assert_eq!(key.host_id, host.id());
        assert_eq!(key.hostname, "srv.example.com");
        assert_eq!(key.port, 2222);
        assert_eq!(key.username, "deploy");
        assert_eq!(key.auth_kind, SshAuthKind::Agent);
        assert!(!format!("{key:?}").contains("secreto"), "la clave no lleva secretos");
    }

    #[test]
    fn private_key_hosts_use_the_private_key_kind() {
        let host = make_host(AuthMethod::private_key("~/.ssh/id_ed25519").expect("ruta de clave"));
        assert_eq!(connection_key(&host).auth_kind, SshAuthKind::PrivateKey);
    }

    #[test]
    fn read_limit_is_capped_before_reaching_the_transport() {
        assert_eq!(clamp_read_limit(MAX_FILE_READ_LIMIT + 1), MAX_FILE_READ_LIMIT);
        assert_eq!(clamp_read_limit(1_024), 1_024);
    }
}

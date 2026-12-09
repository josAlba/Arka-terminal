use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{bail, Context, Result};
use arka_application::RemoteAuth;

/// Minimal russh client handler. Host-key verification is delegated to the
/// `known_hosts` backlog item; for now the app is explicit about it.
pub(crate) struct ClientHandler;

impl russh::client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

pub(crate) type ClientSession = russh::client::Handle<ClientHandler>;

/// Connects and authenticates. Shared by the interactive shell and the metrics
/// probe, so both use exactly the same auth path.
pub(crate) async fn connect(
    hostname: &str,
    port: u16,
    username: &str,
    auth: &RemoteAuth,
) -> Result<ClientSession> {
    let config = Arc::new(russh::client::Config {
        inactivity_timeout: Some(Duration::from_secs(90)),
        ..Default::default()
    });

    let mut session = russh::client::connect(config, (hostname, port), ClientHandler)
        .await
        .with_context(|| format!("no se pudo conectar a {hostname}:{port}"))?;

    let auth_result = match auth {
        RemoteAuth::Password(password) => session.authenticate_password(username, password).await?,
        RemoteAuth::PrivateKey { path } => {
            let path = expand_tilde(path);
            let key_pair = russh::keys::load_secret_key(&path, None)
                .with_context(|| format!("no se pudo leer la clave {}", path.display()))?;
            let hash = session.best_supported_rsa_hash().await?.flatten();
            let key = russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key_pair), hash);
            session.authenticate_publickey(username, key).await?
        }
        RemoteAuth::Agent => {
            bail!("la autenticación con agente SSH todavía no está soportada")
        }
    };

    if !auth_result.success() {
        bail!("autenticación SSH rechazada para {username}@{hostname}");
    }

    Ok(session)
}

pub(crate) fn expand_tilde(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    path.to_path_buf()
}

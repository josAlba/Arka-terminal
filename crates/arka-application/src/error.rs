use thiserror::Error;

use arka_domain::{HostError, HostId, ProfileError, SessionError, SessionId};

/// Error returned by every command and query.
#[derive(Debug, Error)]
pub enum ApplicationError {
    #[error(transparent)]
    Host(#[from] HostError),
    #[error(transparent)]
    Profile(#[from] ProfileError),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Repository(#[from] crate::ports::RepositoryError),
    #[error(transparent)]
    Secret(#[from] crate::ports::SecretError),
    #[error(transparent)]
    Terminal(#[from] crate::ports::TerminalError),
    #[error(transparent)]
    Probe(#[from] crate::ports::ProbeError),
    #[error(transparent)]
    Workspace(#[from] crate::ports::WorkspaceError),
    #[error("host no encontrado: {0}")]
    HostNotFound(HostId),
    #[error("sesión no encontrada: {0}")]
    SessionNotFound(SessionId),
    #[error("la sesión ya estaba cerrada: {0}")]
    SessionAlreadyClosed(SessionId),
    #[error("se requiere una contraseña para guardar el host")]
    PasswordRequired,
    #[error(
        "ya existe el host «{name}» para {username}@{hostname}:{port}; edítalo en lugar de crear uno nuevo"
    )]
    DuplicateHost { name: String, hostname: String, port: u16, username: String },
    #[error("no hay ningún perfil creado todavía")]
    ProfileNotFound,
    #[error("no existe un handler registrado para {0}")]
    HandlerNotRegistered(String),
    #[error("el comando o consulta no es válido: {0}")]
    InvalidInput(String),
}

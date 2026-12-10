use arka_domain::{AuthMethod, Host, Profile, Session, SessionStatus, SessionTarget, Snippet};
use serde::{Deserialize, Serialize};

/// Read model for the host list and the connection form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostView {
    pub id: String,
    pub name: String,
    pub hostname: String,
    pub port: u16,
    pub username: String,
    pub auth_kind: String,
    pub key_path: Option<String>,
    pub tags: Vec<String>,
    pub group: Option<String>,
    pub has_password: bool,
    pub favorite: bool,
    pub updated_at: String,
}

impl HostView {
    #[must_use]
    pub fn from_host(host: &Host, has_password: bool) -> Self {
        let (auth_kind, key_path) = match host.auth() {
            AuthMethod::Agent => ("agent".to_owned(), None),
            AuthMethod::Password => ("password".to_owned(), None),
            AuthMethod::PrivateKey { path } => ("private_key".to_owned(), Some(path.clone())),
        };
        Self {
            id: host.id().to_string(),
            name: host.name().to_owned(),
            hostname: host.hostname().to_owned(),
            port: host.port(),
            username: host.username().to_owned(),
            auth_kind,
            key_path,
            tags: host.tags().map(str::to_owned).collect(),
            group: host.group().map(str::to_owned),
            has_password,
            favorite: host.is_favorite(),
            updated_at: host.updated_at().to_rfc3339(),
        }
    }

    #[must_use]
    pub fn endpoint(&self) -> String {
        format!("{}@{}:{}", self.username, self.hostname, self.port)
    }

    #[must_use]
    pub fn auth_label(&self) -> &str {
        match self.auth_kind.as_str() {
            "password" => "contraseña",
            "private_key" => "clave privada",
            _ => "agente SSH",
        }
    }
}

/// Read model for a reusable command snippet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetView {
    pub id: String,
    pub name: String,
    pub command: String,
    pub tags: Vec<String>,
    pub updated_at: String,
}

impl SnippetView {
    #[must_use]
    pub fn from_snippet(snippet: &Snippet) -> Self {
        Self {
            id: snippet.id().to_string(),
            name: snippet.name().to_owned(),
            command: snippet.command().to_owned(),
            tags: snippet.tags().to_vec(),
            updated_at: snippet.updated_at().to_rfc3339(),
        }
    }
}

/// Read model for the onboarding profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileView {
    pub id: String,
    pub name: String,
    pub email: Option<String>,
    pub accent_hex: String,
    pub avatar_url: Option<String>,
    pub avatar_file: Option<String>,
    pub initials: String,
    pub is_gravatar: bool,
}

impl ProfileView {
    #[must_use]
    pub fn from_profile(profile: &Profile) -> Self {
        let avatar_file = match profile.gravatar_url(256) {
            Some(_) => None,
            None => match profile.avatar() {
                arka_domain::AvatarSource::LocalFile { path } => Some(path.clone()),
                _ => None,
            },
        };
        Self {
            id: profile.id().to_string(),
            name: profile.name().to_owned(),
            email: profile.email().map(str::to_owned),
            accent_hex: profile.accent().to_hex(),
            avatar_url: profile.gravatar_url(256),
            avatar_file,
            initials: profile.initials(),
            is_gravatar: matches!(profile.avatar(), arka_domain::AvatarSource::Gravatar { .. }),
        }
    }
}

/// Read model for a live terminal tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    pub id: String,
    pub target: String,
    pub host_id: Option<String>,
    pub is_local: bool,
    pub status: String,
    pub cwd: Option<String>,
    pub opened_at: String,
}

impl SessionView {
    #[must_use]
    pub fn from_session(session: &Session) -> Self {
        let (target, host_id, is_local) = match session.target() {
            SessionTarget::Local => ("Local".to_owned(), None, true),
            SessionTarget::Remote { host_id } => {
                (host_id.to_string(), Some(host_id.to_string()), false)
            }
        };
        let status = match session.status() {
            SessionStatus::Connecting => "connecting",
            SessionStatus::Connected => "connected",
            SessionStatus::Closed => "closed",
            SessionStatus::Failed => "failed",
        };
        Self {
            id: session.id().to_string(),
            target,
            host_id,
            is_local,
            status: status.to_owned(),
            cwd: session.cwd().map(str::to_owned),
            opened_at: session.opened_at().to_rfc3339(),
        }
    }
}

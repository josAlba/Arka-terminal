use arka_domain::{
    AlertThresholds, AuthMethod, Host, Profile, Session, SessionStatus, SessionTarget, Snippet,
};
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
    /// Id of the saved bastion used to reach this host (ProxyJump, ARK-109).
    pub jump_host_id: Option<String>,
    pub has_password: bool,
    pub favorite: bool,
    /// Whether an interactive shell may be opened (ARK-313).
    pub shell_enabled: bool,
    /// Per-host alert thresholds (ARK-310).
    pub alert_thresholds: AlertThresholds,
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
            jump_host_id: host.jump_host_id().map(|id| id.to_string()),
            has_password,
            favorite: host.is_favorite(),
            shell_enabled: host.shell_enabled(),
            alert_thresholds: host.alert_thresholds(),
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
    /// Image URL the avatar renderer should load: a `file://` URI for a local
    /// avatar or the Gravatar URL when enabled.
    pub avatar_url: Option<String>,
    /// Raw path of the avatar rendered, if it is local (cache first).
    pub avatar_file: Option<String>,
    /// Local avatar chosen by the user (before caching).
    pub avatar_local: Option<String>,
    /// Cached copy under the data directory, when present.
    pub avatar_cache: Option<String>,
    /// Whether Gravatar may be contacted at all (ARK-404).
    pub use_gravatar: bool,
    pub initials: String,
    pub is_gravatar: bool,
}

impl ProfileView {
    #[must_use]
    pub fn from_profile(profile: &Profile) -> Self {
        let avatar_file = profile.avatar_display_path().map(str::to_owned);
        let avatar_url = match &avatar_file {
            Some(path) => Some(file_uri(path)),
            None => profile.gravatar_url(256),
        };
        Self {
            id: profile.id().to_string(),
            name: profile.name().to_owned(),
            email: profile.email().map(str::to_owned),
            accent_hex: profile.accent().to_hex(),
            avatar_url,
            avatar_file,
            avatar_local: profile.avatar_local().map(str::to_owned),
            avatar_cache: profile.avatar_cache().map(str::to_owned),
            use_gravatar: profile.use_gravatar(),
            initials: profile.initials(),
            is_gravatar: profile.gravatar_url(256).is_some(),
        }
    }
}

/// Builds a `file://` URI understood by the egui image loaders.
///
/// Paths are already absolute; this only prepends the scheme. It is best effort
/// and never panics: a path with spaces is passed through unchanged.
fn file_uri(path: &str) -> String {
    format!("file://{path}")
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

#[cfg(test)]
mod tests {
    use super::*;
    use arka_domain::{Host, HostId, NewHost, Profile, ProfileId};
    use chrono::DateTime;

    fn profile() -> Profile {
        Profile::new(
            ProfileId::new(),
            "José Alba",
            Some("jose@example.com".into()),
            Some("#0ea5e9".into()),
            DateTime::from_timestamp(1_700_000_000, 0).expect("timestamp"),
        )
        .expect("perfil válido")
    }

    #[test]
    fn host_view_exposes_the_jump_host_id() {
        let bastion = HostId::new();
        let host = Host::create(
            HostId::new(),
            NewHost {
                name: "Prod".into(),
                hostname: "prod.example.com".into(),
                port: None,
                username: "deploy".into(),
                auth: arka_domain::AuthMethod::Agent,
                tags: Vec::new(),
                group: None,
                jump_host_id: Some(bastion),
                shell_enabled: true,
            },
            DateTime::from_timestamp(1_700_000_000, 0).expect("timestamp"),
        )
        .expect("host válido");

        let view = HostView::from_host(&host, false);

        assert_eq!(view.jump_host_id.as_deref(), Some(bastion.to_string().as_str()));
    }

    #[test]
    fn profile_view_uses_gravatar_when_enabled() {
        let view = ProfileView::from_profile(&profile());
        assert!(view.use_gravatar);
        assert!(view.is_gravatar);
        assert!(view.avatar_url.unwrap().contains("gravatar.com"));
        assert!(view.avatar_file.is_none());
    }

    #[test]
    fn profile_view_without_gravatar_never_exposes_a_url() {
        let mut profile = profile();
        profile.set_use_gravatar(false, profile.updated_at());
        let view = ProfileView::from_profile(&profile);
        assert!(!view.use_gravatar);
        assert!(!view.is_gravatar);
        assert!(view.avatar_url.is_none());
        assert_eq!(view.initials, "JA");
    }

    #[test]
    fn profile_view_prefers_the_cached_local_avatar() {
        let mut profile = profile();
        profile
            .set_local_avatar(
                Some("/home/jose/foto.png".into()),
                Some("/data/avatars/perfil.png".into()),
                profile.updated_at(),
            )
            .expect("avatar válido");
        let view = ProfileView::from_profile(&profile);
        assert_eq!(view.avatar_local.as_deref(), Some("/home/jose/foto.png"));
        assert_eq!(view.avatar_cache.as_deref(), Some("/data/avatars/perfil.png"));
        assert_eq!(view.avatar_file.as_deref(), Some("/data/avatars/perfil.png"));
        assert_eq!(view.avatar_url.as_deref(), Some("file:///data/avatars/perfil.png"));
        assert!(!view.is_gravatar);
    }
}

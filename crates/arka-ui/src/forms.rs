use arka_application::{
    CreateHost, CreateSnippet, HostView, KnownHostKeyView, ProfileView, QuickConnect, SaveProfile,
    SnippetView, UpdateHost, UpdateSnippet,
};
use arka_domain::{gravatar_hash, AccentColor, AuthMethod, Email, HostId, SnippetId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    Agent,
    Password,
    PrivateKey,
}

/// Editable state of the first-run onboarding modal.
#[derive(Debug, Clone)]
pub struct ProfileDraft {
    pub editing: bool,
    pub step: usize,
    pub name: String,
    pub email: String,
    pub accent: String,
    /// Absolute path to a local avatar chosen by the user (ARK-402).
    pub avatar_local: String,
    /// Whether Gravatar may be contacted at all (ARK-404).
    pub use_gravatar: bool,
    pub error: Option<String>,
}

impl ProfileDraft {
    #[must_use]
    pub fn onboarding() -> Self {
        Self {
            editing: false,
            step: 0,
            name: String::new(),
            email: String::new(),
            accent: "#2dd4bf".into(),
            avatar_local: String::new(),
            use_gravatar: true,
            error: None,
        }
    }

    #[must_use]
    pub fn from_view(view: &ProfileView) -> Self {
        Self {
            editing: true,
            step: 3,
            name: view.name.clone(),
            email: view.email.clone().unwrap_or_default(),
            accent: view.accent_hex.clone(),
            avatar_local: view.avatar_local.clone().unwrap_or_default(),
            use_gravatar: view.use_gravatar,
            error: None,
        }
    }

    pub const STEP_COUNT: usize = 4;

    #[must_use]
    pub fn step_title(&self) -> &'static str {
        if self.editing {
            return "Edita tu perfil";
        }
        match self.step {
            0 => "¿Cómo te llamas?",
            1 => "Tu avatar",
            2 => "Elige tu color",
            _ => "Todo listo",
        }
    }

    /// Gravatar URL for the live preview.
    ///
    /// Returns `None` when the user disabled Gravatar (ARK-404) or picked a
    /// local avatar (which always wins, ARK-402).
    #[must_use]
    pub fn gravatar_url(&self) -> Option<String> {
        if !self.use_gravatar || !self.avatar_local.trim().is_empty() {
            return None;
        }
        let email = self.email.trim();
        if !email.is_empty() && email.contains('@') {
            Some(format!(
                "https://www.gravatar.com/avatar/{}?d=identicon&s=200",
                gravatar_hash(email)
            ))
        } else {
            None
        }
    }

    /// Whether the draft points at a usable local image path. Pure shape check;
    /// `app.rs` also verifies the file exists and its size.
    #[must_use]
    pub fn has_local_avatar(&self) -> bool {
        !self.avatar_local.trim().is_empty()
    }

    /// Pure path-shape validation for the local avatar field.
    pub fn validate_avatar_path(&self) -> Result<(), String> {
        let path = self.avatar_local.trim();
        if path.is_empty() {
            return Ok(());
        }
        arka_domain::profile::validate_avatar_path(path)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    pub fn validate_current(&mut self) -> bool {
        self.error = None;
        if let Err(error) = self.validate_avatar_path() {
            self.error = Some(error);
            return false;
        }
        match self.step {
            0 => {
                if self.name.trim().is_empty() {
                    self.error = Some("El nombre no puede estar vacío.".into());
                    return false;
                }
            }
            1 => {
                if !self.email.trim().is_empty() && Email::parse(&self.email).is_err() {
                    self.error = Some("Ese email no parece válido.".into());
                    return false;
                }
            }
            2 => {
                if AccentColor::parse_hex(&self.accent).is_err() {
                    self.error = Some("Usa un color con formato #RRGGBB.".into());
                    return false;
                }
            }
            _ => {
                if self.name.trim().is_empty() {
                    self.error = Some("El nombre no puede estar vacío.".into());
                    return false;
                }
            }
        }
        true
    }

    pub fn next(&mut self) {
        if self.validate_current() && self.step + 1 < Self::STEP_COUNT {
            self.step += 1;
        }
    }

    pub fn back(&mut self) {
        self.error = None;
        if self.step > 0 {
            self.step -= 1;
        }
    }

    #[must_use]
    pub fn command(&self) -> SaveProfile {
        SaveProfile {
            name: self.name.trim().to_owned(),
            email: Some(self.email.trim().to_owned()).filter(|email| !email.is_empty()),
            accent_hex: Some(self.accent.trim().to_owned()),
        }
    }
}

/// Editable state of the host create/edit modal.
#[derive(Debug, Clone)]
pub struct HostDraft {
    pub editing: Option<String>,
    pub name: String,
    pub hostname: String,
    pub port: String,
    pub username: String,
    pub auth: AuthKind,
    pub key_path: String,
    pub password: String,
    pub tags: String,
    pub group: String,
    pub known_keys: Vec<KnownHostKeyView>,
    pub known_hosts_error: Option<String>,
    pub error: Option<String>,
}

impl Default for HostDraft {
    fn default() -> Self {
        Self {
            editing: None,
            name: String::new(),
            hostname: String::new(),
            port: "22".into(),
            username: String::new(),
            auth: AuthKind::Agent,
            key_path: String::new(),
            password: String::new(),
            tags: String::new(),
            group: String::new(),
            known_keys: Vec::new(),
            known_hosts_error: None,
            error: None,
        }
    }
}

impl HostDraft {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn from_view(view: &HostView) -> Self {
        let auth = match view.auth_kind.as_str() {
            "password" => AuthKind::Password,
            "private_key" => AuthKind::PrivateKey,
            _ => AuthKind::Agent,
        };
        Self {
            editing: Some(view.id.clone()),
            name: view.name.clone(),
            hostname: view.hostname.clone(),
            port: view.port.to_string(),
            username: view.username.clone(),
            auth,
            key_path: view.key_path.clone().unwrap_or_default(),
            password: String::new(),
            tags: view.tags.join(", "),
            group: view.group.clone().unwrap_or_default(),
            known_keys: Vec::new(),
            known_hosts_error: None,
            error: None,
        }
    }

    /// One line per recorded host key (`algorithm  SHA256:…`), or the Spanish
    /// empty-state message. Fingerprints are public, so they are safe to show.
    #[must_use]
    pub fn known_keys_lines(&self) -> Vec<String> {
        if self.known_keys.is_empty() {
            return vec!["sin clave registrada en known_hosts".to_owned()];
        }
        self.known_keys
            .iter()
            .map(|key| format!("{}  {}", key.algorithm, key.fingerprint))
            .collect()
    }

    #[must_use]
    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    pub fn validate(&mut self) -> Result<(), String> {
        self.error = None;
        if self.name.trim().is_empty() {
            return Err("Ponle un nombre al host.".into());
        }
        if self.hostname.trim().is_empty() {
            return Err("El hostname o IP es obligatorio.".into());
        }
        if self.username.trim().is_empty() {
            return Err("El usuario SSH es obligatorio.".into());
        }
        let port = self.port_u16()?;
        if port == 0 {
            return Err("El puerto debe estar entre 1 y 65535.".into());
        }
        if self.auth == AuthKind::PrivateKey && self.key_path.trim().is_empty() {
            return Err("Indica la ruta de la clave privada.".into());
        }
        if self.auth == AuthKind::Password && !self.is_editing() && self.password.is_empty() {
            return Err("Escribe la contraseña SSH.".into());
        }
        Ok(())
    }

    pub fn port_u16(&self) -> Result<u16, String> {
        self.port
            .trim()
            .parse::<u16>()
            .map_err(|_| "El puerto debe ser un número entre 1 y 65535.".to_owned())
    }

    #[must_use]
    pub fn auth_method(&self) -> AuthMethod {
        match self.auth {
            AuthKind::Agent => AuthMethod::Agent,
            AuthKind::Password => AuthMethod::Password,
            AuthKind::PrivateKey => {
                AuthMethod::PrivateKey { path: self.key_path.trim().to_owned() }
            }
        }
    }

    #[must_use]
    pub fn tag_list(&self) -> Vec<String> {
        self.tags
            .split(',')
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .collect()
    }

    pub fn create_command(&mut self) -> Result<CreateHost, String> {
        self.validate()?;
        Ok(CreateHost {
            name: self.name.trim().to_owned(),
            hostname: self.hostname.trim().to_owned(),
            port: Some(self.port_u16()?),
            username: self.username.trim().to_owned(),
            auth: self.auth_method(),
            tags: self.tag_list(),
            group: Some(self.group.trim().to_owned()).filter(|group| !group.is_empty()),
            jump_host_id: None,
            password: Some(self.password.clone()).filter(|password| !password.is_empty()),
        })
    }

    pub fn update_command(&mut self) -> Result<UpdateHost, String> {
        self.validate()?;
        let id = self
            .editing
            .as_deref()
            .ok_or_else(|| "Falta el identificador del host.".to_owned())?
            .parse::<HostId>()
            .map_err(|_| "Identificador de host inválido.".to_owned())?;
        Ok(UpdateHost {
            id,
            name: self.name.trim().to_owned(),
            hostname: self.hostname.trim().to_owned(),
            port: self.port_u16()?,
            username: self.username.trim().to_owned(),
            auth: self.auth_method(),
            tags: self.tag_list(),
            group: Some(self.group.trim().to_owned()).filter(|group| !group.is_empty()),
            jump_host_id: None,
            password: Some(self.password.clone()).filter(|password| !password.is_empty()),
        })
    }
}

/// Editable state of the snippet create/edit modal.
#[derive(Debug, Clone, Default)]
pub struct SnippetDraft {
    pub editing: Option<String>,
    pub name: String,
    pub command: String,
    pub tags: String,
    pub error: Option<String>,
}

impl SnippetDraft {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn from_view(view: &SnippetView) -> Self {
        Self {
            editing: Some(view.id.clone()),
            name: view.name.clone(),
            command: view.command.clone(),
            tags: view.tags.join(", "),
            error: None,
        }
    }

    #[must_use]
    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// Comma separated tags, trimmed and without empty entries. The domain
    /// normalizes (strips `#`, sorts and dedups) before saving.
    #[must_use]
    pub fn tag_list(&self) -> Vec<String> {
        self.tags
            .split(',')
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .collect()
    }

    pub fn validate(&mut self) -> Result<(), String> {
        self.error = None;
        if self.name.trim().is_empty() {
            return Err("Ponle un nombre al snippet.".into());
        }
        if self.command.trim().is_empty() {
            return Err("El comando del snippet no puede estar vacío.".into());
        }
        Ok(())
    }

    pub fn create_command(&mut self) -> Result<CreateSnippet, String> {
        self.validate()?;
        Ok(CreateSnippet {
            name: self.name.trim().to_owned(),
            command: self.command.clone(),
            tags: self.tag_list(),
        })
    }

    pub fn update_command(&mut self) -> Result<UpdateSnippet, String> {
        self.validate()?;
        let id = self
            .editing
            .as_deref()
            .ok_or_else(|| "Falta el identificador del snippet.".to_owned())?
            .parse::<SnippetId>()
            .map_err(|_| "Identificador de snippet inválido.".to_owned())?;
        Ok(UpdateSnippet {
            id,
            name: self.name.trim().to_owned(),
            command: self.command.clone(),
            tags: self.tag_list(),
        })
    }
}

/// Editable state of the "Conexión rápida" modal.
///
/// Nothing here is persisted: the draft builds a [`QuickConnect`] command that
/// creates an ephemeral host in the application layer.
#[derive(Debug, Clone)]
pub struct QuickConnectDraft {
    pub name: String,
    pub hostname: String,
    pub port: String,
    pub username: String,
    pub auth: AuthKind,
    pub key_path: String,
    pub password: String,
    pub error: Option<String>,
}

impl Default for QuickConnectDraft {
    fn default() -> Self {
        Self {
            name: String::new(),
            hostname: String::new(),
            port: "22".into(),
            username: String::new(),
            auth: AuthKind::Agent,
            key_path: String::new(),
            password: String::new(),
            error: None,
        }
    }
}

impl QuickConnectDraft {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn validate(&mut self) -> Result<(), String> {
        self.error = None;
        if self.hostname.trim().is_empty() {
            return Err("El hostname o IP es obligatorio.".into());
        }
        if self.username.trim().is_empty() {
            return Err("El usuario SSH es obligatorio.".into());
        }
        let port = self.port_u16()?;
        if port == 0 {
            return Err("El puerto debe estar entre 1 y 65535.".into());
        }
        if self.auth == AuthKind::PrivateKey && self.key_path.trim().is_empty() {
            return Err("Indica la ruta de la clave privada.".into());
        }
        if self.auth == AuthKind::Password && self.password.is_empty() {
            return Err("Escribe la contraseña SSH.".into());
        }
        Ok(())
    }

    pub fn port_u16(&self) -> Result<u16, String> {
        self.port
            .trim()
            .parse::<u16>()
            .map_err(|_| "El puerto debe ser un número entre 1 y 65535.".to_owned())
    }

    #[must_use]
    pub fn auth_method(&self) -> AuthMethod {
        match self.auth {
            AuthKind::Agent => AuthMethod::Agent,
            AuthKind::Password => AuthMethod::Password,
            AuthKind::PrivateKey => {
                AuthMethod::PrivateKey { path: self.key_path.trim().to_owned() }
            }
        }
    }

    /// Tab title: the optional name, or `user@host` when it is empty.
    #[must_use]
    pub fn title(&self) -> String {
        let name = self.name.trim();
        if name.is_empty() {
            format!("{}@{}", self.username.trim(), self.hostname.trim())
        } else {
            name.to_owned()
        }
    }

    /// Secondary label for the tab: `user@host:port`.
    #[must_use]
    pub fn endpoint(&self) -> String {
        format!("{}@{}:{}", self.username.trim(), self.hostname.trim(), self.port.trim())
    }

    pub fn command(&mut self, cols: u16, rows: u16) -> Result<QuickConnect, String> {
        self.validate()?;
        Ok(QuickConnect {
            name: self.title(),
            hostname: self.hostname.trim().to_owned(),
            port: self.port_u16()?,
            username: self.username.trim().to_owned(),
            auth: self.auth_method(),
            password: Some(self.password.clone()).filter(|password| !password.is_empty()),
            cols,
            rows,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_draft_validates_and_builds_a_create_command() {
        let mut draft = SnippetDraft::new();
        assert!(draft.create_command().is_err(), "un snippet sin nombre no es válido");

        draft.name = "  Desplegar api ".into();
        draft.command = " kubectl rollout restart deploy/api ".into();
        draft.tags = "ops, k8s, , #prod".into();

        let command = draft.create_command().unwrap();
        assert_eq!(command.name, "Desplegar api");
        assert_eq!(command.command, " kubectl rollout restart deploy/api ");
        assert_eq!(command.tags, vec!["ops".to_owned(), "k8s".to_owned(), "#prod".to_owned()]);
    }

    #[test]
    fn snippet_draft_requires_a_command() {
        let mut draft = SnippetDraft::new();
        draft.name = "Listar".into();
        draft.command = "  \n ".into();

        let error = draft.create_command().unwrap_err();
        assert!(error.contains("comando"), "mensaje inesperado: {error}");
    }

    #[test]
    fn snippet_draft_builds_an_update_command_with_its_id() {
        let id = SnippetId::new();
        let view = SnippetView {
            id: id.to_string(),
            name: "Ver logs".into(),
            command: "kubectl logs -f deploy/api".into(),
            tags: vec!["k8s".into()],
            updated_at: "2026-01-01T00:00:00Z".into(),
        };
        let mut draft = SnippetDraft::from_view(&view);

        assert!(draft.is_editing());
        assert_eq!(draft.tags, "k8s");

        draft.command = "kubectl logs -f deploy/api -n prod".into();
        let command = draft.update_command().unwrap();
        assert_eq!(command.id, id);
        assert_eq!(command.name, "Ver logs");
        assert_eq!(command.command, "kubectl logs -f deploy/api -n prod");
        assert_eq!(command.tags, vec!["k8s".to_owned()]);
    }

    #[test]
    fn snippet_draft_rejects_an_invalid_id_when_editing() {
        let mut draft = SnippetDraft {
            editing: Some("no-es-un-uuid".into()),
            name: "Listar".into(),
            command: "ls".into(),
            ..SnippetDraft::new()
        };
        assert!(draft.update_command().is_err());
    }

    #[test]
    fn profile_draft_validates_required_name() {
        let mut draft = ProfileDraft::onboarding();
        assert!(!draft.validate_current());
        assert!(draft.error.is_some());
        draft.name = "José".into();
        assert!(draft.validate_current());
        draft.next();
        assert_eq!(draft.step, 1);
    }

    #[test]
    fn profile_draft_builds_gravatar_url() {
        let mut draft = ProfileDraft::onboarding();
        draft.email = "jose@example.com".into();
        let url = draft.gravatar_url().unwrap();
        assert!(url.contains("gravatar.com"));
        assert!(url.contains("s=200"));
    }

    #[test]
    fn profile_draft_disables_gravatar_for_privacy_or_local_avatar() {
        let mut draft = ProfileDraft::onboarding();
        draft.email = "jose@example.com".into();
        draft.use_gravatar = false;
        assert!(draft.gravatar_url().is_none(), "Gravatar desactivado no genera URL");

        draft.use_gravatar = true;
        draft.avatar_local = "/home/jose/foto.png".into();
        assert!(draft.gravatar_url().is_none(), "el avatar local gana a Gravatar");
        assert!(draft.has_local_avatar());
        assert!(draft.validate_avatar_path().is_ok());
    }

    #[test]
    fn profile_draft_rejects_a_relative_avatar_path() {
        let mut draft = ProfileDraft::onboarding();
        draft.name = "José".into();
        draft.avatar_local = "foto.png".into();
        assert!(!draft.validate_current());
        assert!(draft.error.unwrap().contains("absoluta"));
    }

    #[test]
    fn host_draft_validates_and_builds_password_command() {
        let mut draft = HostDraft::new();
        draft.name = "Prod".into();
        draft.hostname = "prod.example.com".into();
        draft.username = "deploy".into();
        draft.auth = AuthKind::Password;
        draft.password = "secret".into();
        draft.tags = "prod, web".into();

        let command = draft.create_command().unwrap();
        assert_eq!(command.port, Some(22));
        assert_eq!(command.tags, vec!["prod", "web"]);
        assert_eq!(command.password.as_deref(), Some("secret"));
    }

    #[test]
    fn host_draft_requires_existing_password_when_editing() {
        let mut draft = HostDraft {
            editing: Some("00000000-0000-0000-0000-000000000000".into()),
            name: "Prod".into(),
            hostname: "prod.example.com".into(),
            username: "deploy".into(),
            auth: AuthKind::Password,
            password: String::new(),
            ..HostDraft::new()
        };
        assert!(draft.update_command().is_ok());
    }

    #[test]
    fn host_draft_rejects_bad_port() {
        let mut draft = HostDraft::new();
        draft.name = "Prod".into();
        draft.hostname = "prod.example.com".into();
        draft.username = "deploy".into();
        draft.port = "99999".into();
        assert!(draft.create_command().is_err());
    }

    #[test]
    fn host_draft_defaults_to_no_known_keys() {
        let draft = HostDraft::new();

        assert!(draft.known_keys.is_empty());
        assert_eq!(draft.known_keys_lines(), vec!["sin clave registrada en known_hosts"]);
    }

    #[test]
    fn host_draft_summarizes_known_keys_with_algorithm_and_fingerprint() {
        let mut draft = HostDraft::new();
        draft.known_keys = vec![
            KnownHostKeyView { algorithm: "ssh-ed25519".into(), fingerprint: "SHA256:abc".into() },
            KnownHostKeyView { algorithm: "rsa-sha2-512".into(), fingerprint: "SHA256:def".into() },
        ];

        let lines = draft.known_keys_lines();

        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("ssh-ed25519"), "línea inesperada: {}", lines[0]);
        assert!(lines[0].contains("SHA256:abc"), "línea inesperada: {}", lines[0]);
        assert!(lines[1].contains("SHA256:def"), "línea inesperada: {}", lines[1]);
    }

    #[test]
    fn quick_connect_draft_requires_host_and_user() {
        let mut draft = QuickConnectDraft::new();
        assert!(draft.command(80, 24).is_err(), "sin host no es válido");

        draft.hostname = "quick.example.com".into();
        assert!(draft.command(80, 24).is_err(), "sin usuario no es válido");

        draft.username = "deploy".into();
        assert!(draft.command(80, 24).is_ok(), "el agente no necesita secreto");
    }

    #[test]
    fn quick_connect_draft_defaults_the_title_to_user_at_host() {
        let mut draft = QuickConnectDraft::new();
        draft.hostname = "quick.example.com".into();
        draft.username = "deploy".into();
        draft.port = "2222".into();

        assert_eq!(draft.title(), "deploy@quick.example.com");
        assert_eq!(draft.endpoint(), "deploy@quick.example.com:2222");

        let command = draft.command(120, 40).unwrap();
        assert_eq!(command.name, "deploy@quick.example.com");
        assert_eq!(command.hostname, "quick.example.com");
        assert_eq!(command.port, 2222);
        assert_eq!(command.username, "deploy");
        assert_eq!(command.auth, AuthMethod::Agent);
        assert_eq!(command.password, None);
        assert_eq!((command.cols, command.rows), (120, 40));
    }

    #[test]
    fn quick_connect_draft_keeps_an_explicit_name_and_password() {
        let mut draft = QuickConnectDraft::new();
        draft.name = "  Servidor de pruebas ".into();
        draft.hostname = "quick.example.com".into();
        draft.username = "deploy".into();
        draft.auth = AuthKind::Password;
        draft.password = "s3cret".into();

        let command = draft.command(80, 24).unwrap();
        assert_eq!(command.name, "Servidor de pruebas");
        assert_eq!(command.auth, AuthMethod::Password);
        assert_eq!(command.password.as_deref(), Some("s3cret"));
        assert_eq!(draft.title(), "Servidor de pruebas");
    }

    #[test]
    fn quick_connect_draft_requires_password_or_key_path() {
        let mut draft = QuickConnectDraft::new();
        draft.hostname = "quick.example.com".into();
        draft.username = "deploy".into();
        draft.auth = AuthKind::Password;
        assert!(draft.command(80, 24).unwrap_err().contains("contraseña"));

        draft.auth = AuthKind::PrivateKey;
        assert!(draft.command(80, 24).unwrap_err().contains("clave"));

        draft.key_path = "~/.ssh/id_ed25519".into();
        let command = draft.command(80, 24).unwrap();
        assert_eq!(command.auth, AuthMethod::PrivateKey { path: "~/.ssh/id_ed25519".into() });
    }

    #[test]
    fn quick_connect_draft_rejects_a_bad_port() {
        let mut draft = QuickConnectDraft::new();
        draft.hostname = "quick.example.com".into();
        draft.username = "deploy".into();
        draft.port = "99999".into();

        assert!(draft.command(80, 24).is_err());
    }
}

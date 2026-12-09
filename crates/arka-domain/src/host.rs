use std::{collections::BTreeSet, fmt, str::FromStr};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

pub const DEFAULT_SSH_PORT: u16 = 22;
pub const MAX_DISPLAY_NAME_LEN: usize = 64;
pub const MAX_HOSTNAME_LEN: usize = 255;
pub const MAX_TAG_LEN: usize = 32;

/// Errors raised while validating host data.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HostError {
    #[error("el nombre no puede estar vacío")]
    EmptyName,
    #[error("el nombre no puede superar {MAX_DISPLAY_NAME_LEN} caracteres")]
    NameTooLong,
    #[error("el host no puede estar vacío")]
    EmptyHostname,
    #[error("el host no puede superar {MAX_HOSTNAME_LEN} caracteres")]
    HostnameTooLong,
    #[error("el host contiene caracteres inválidos")]
    InvalidHostname,
    #[error("el puerto debe estar entre 1 y 65535")]
    InvalidPort,
    #[error("el usuario no puede estar vacío")]
    EmptyUsername,
    #[error("el usuario contiene caracteres inválidos")]
    InvalidUsername,
    #[error("la etiqueta no puede estar vacía")]
    EmptyTag,
    #[error("la etiqueta no puede superar {MAX_TAG_LEN} caracteres")]
    TagTooLong,
    #[error("la etiqueta contiene caracteres inválidos")]
    InvalidTag,
    #[error("el grupo no puede estar vacío")]
    EmptyGroup,
    #[error("la ruta de la clave privada no puede estar vacía")]
    EmptyKeyPath,
    #[error("identificador de host inválido: {0}")]
    InvalidId(String),
}

/// Strongly typed host identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HostId(Uuid);

impl HostId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    #[must_use]
    pub const fn from_uuid(value: Uuid) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl Default for HostId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for HostId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for HostId {
    type Err = HostError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s).map(Self).map_err(|_| HostError::InvalidId(s.to_owned()))
    }
}

/// Human friendly name for a host ("Producción", "Casa", ...).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DisplayName(String);

impl DisplayName {
    pub fn parse(raw: impl Into<String>) -> Result<Self, HostError> {
        let value = raw.into();
        let value = value.trim();
        if value.is_empty() {
            return Err(HostError::EmptyName);
        }
        if value.chars().count() > MAX_DISPLAY_NAME_LEN {
            return Err(HostError::NameTooLong);
        }
        Ok(Self(value.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DisplayName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// DNS name, IPv4 or bracketed IPv6 address.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Hostname(String);

impl Hostname {
    pub fn parse(raw: impl Into<String>) -> Result<Self, HostError> {
        let value = raw.into();
        let value = value.trim().to_ascii_lowercase();
        if value.is_empty() {
            return Err(HostError::EmptyHostname);
        }
        if value.len() > MAX_HOSTNAME_LEN {
            return Err(HostError::HostnameTooLong);
        }
        let valid = value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'));
        if !valid {
            return Err(HostError::InvalidHostname);
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Hostname {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// TCP port, guaranteed to be in `1..=65535`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Port(u16);

impl Port {
    pub fn new(value: u16) -> Result<Self, HostError> {
        if value == 0 {
            Err(HostError::InvalidPort)
        } else {
            Ok(Self(value))
        }
    }

    #[must_use]
    pub const fn value(self) -> u16 {
        self.0
    }
}

impl Default for Port {
    fn default() -> Self {
        Self(DEFAULT_SSH_PORT)
    }
}

impl fmt::Display for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Remote login name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Username(String);

impl Username {
    pub fn parse(raw: impl Into<String>) -> Result<Self, HostError> {
        let value = raw.into();
        let value = value.trim();
        if value.is_empty() {
            return Err(HostError::EmptyUsername);
        }
        if value.chars().count() > 64 {
            return Err(HostError::InvalidUsername);
        }
        let valid =
            value.chars().all(|c| !c.is_whitespace() && !matches!(c, ':' | '/' | '\\' | '@'));
        if !valid {
            return Err(HostError::InvalidUsername);
        }
        Ok(Self(value.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Username {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Free-form label used to filter and group hosts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Tag(String);

impl Tag {
    pub fn parse(raw: impl Into<String>) -> Result<Self, HostError> {
        let value = raw.into();
        let value = value.trim().trim_start_matches('#');
        if value.is_empty() {
            return Err(HostError::EmptyTag);
        }
        if value.chars().count() > MAX_TAG_LEN {
            return Err(HostError::TagTooLong);
        }
        if value.chars().any(|c| c == ',' || c.is_control()) {
            return Err(HostError::InvalidTag);
        }
        Ok(Self(value.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Optional grouping label ("AWS", "Oficina", ...).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GroupName(String);

impl GroupName {
    pub fn parse(raw: impl Into<String>) -> Result<Self, HostError> {
        let value = raw.into();
        let value = value.trim();
        if value.is_empty() {
            return Err(HostError::EmptyGroup);
        }
        Ok(Self(value.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GroupName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How Arka should authenticate against a host.
///
/// Secrets are never stored in the domain: only the *method* is modelled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuthMethod {
    /// Use the running SSH agent (`SSH_AUTH_SOCK`).
    Agent,
    /// Password stored in the OS secret store adapter.
    Password,
    /// OpenSSH private key on disk.
    PrivateKey { path: String },
}

impl AuthMethod {
    pub fn private_key(path: impl Into<String>) -> Result<Self, HostError> {
        let path = path.into();
        if path.trim().is_empty() {
            return Err(HostError::EmptyKeyPath);
        }
        Ok(Self::PrivateKey { path })
    }

    #[must_use]
    pub const fn requires_password(&self) -> bool {
        matches!(self, Self::Password)
    }

    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Agent => "agente SSH",
            Self::Password => "contraseña",
            Self::PrivateKey { .. } => "clave privada",
        }
    }
}

/// Input required to create a new host.
#[derive(Debug, Clone)]
pub struct NewHost {
    pub name: String,
    pub hostname: String,
    pub port: Option<u16>,
    pub username: String,
    pub auth: AuthMethod,
    pub tags: Vec<String>,
    pub group: Option<String>,
}

/// Input required to update an existing host.
#[derive(Debug, Clone)]
pub struct HostUpdate {
    pub name: String,
    pub hostname: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthMethod,
    pub tags: Vec<String>,
    pub group: Option<String>,
}

/// Aggregate root: a saved SSH endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    id: HostId,
    name: DisplayName,
    hostname: Hostname,
    port: Port,
    username: Username,
    auth: AuthMethod,
    tags: BTreeSet<Tag>,
    group: Option<GroupName>,
    favorite: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl Host {
    pub fn create(id: HostId, new: NewHost, now: DateTime<Utc>) -> Result<Self, HostError> {
        let host = Self {
            id,
            name: DisplayName::parse(new.name)?,
            hostname: Hostname::parse(new.hostname)?,
            port: Port::new(new.port.unwrap_or(DEFAULT_SSH_PORT))?,
            username: Username::parse(new.username)?,
            auth: new.auth,
            tags: parse_tags(new.tags)?,
            group: parse_group(new.group)?,
            favorite: false,
            created_at: now,
            updated_at: now,
        };
        Ok(host)
    }

    /// Creates a copy under a new identity, preserving the connection data
    /// (endpoint, auth, tags, group) and resetting both timestamps.
    pub fn duplicate(
        &self,
        new_id: HostId,
        new_name: impl Into<String>,
        now: DateTime<Utc>,
    ) -> Result<Self, HostError> {
        Ok(Self {
            id: new_id,
            name: DisplayName::parse(new_name)?,
            hostname: self.hostname.clone(),
            port: self.port,
            username: self.username.clone(),
            auth: self.auth.clone(),
            tags: self.tags.clone(),
            group: self.group.clone(),
            favorite: self.favorite,
            created_at: now,
            updated_at: now,
        })
    }

    /// Rebuilds a host from persisted data without generating a new identity.
    #[allow(clippy::too_many_arguments)]
    pub fn restore(
        id: HostId,
        name: impl Into<String>,
        hostname: impl Into<String>,
        port: u16,
        username: impl Into<String>,
        auth: AuthMethod,
        tags: Vec<String>,
        group: Option<String>,
        favorite: bool,
        created_at: DateTime<Utc>,
        updated_at: DateTime<Utc>,
    ) -> Result<Self, HostError> {
        Ok(Self {
            id,
            name: DisplayName::parse(name)?,
            hostname: Hostname::parse(hostname)?,
            port: Port::new(port)?,
            username: Username::parse(username)?,
            auth,
            tags: parse_tags(tags)?,
            group: parse_group(group)?,
            favorite,
            created_at,
            updated_at,
        })
    }

    pub fn apply_update(
        &mut self,
        update: HostUpdate,
        now: DateTime<Utc>,
    ) -> Result<(), HostError> {
        let name = DisplayName::parse(update.name)?;
        let hostname = Hostname::parse(update.hostname)?;
        let port = Port::new(update.port)?;
        let username = Username::parse(update.username)?;
        let tags = parse_tags(update.tags)?;
        let group = parse_group(update.group)?;

        self.name = name;
        self.hostname = hostname;
        self.port = port;
        self.username = username;
        self.auth = update.auth;
        self.tags = tags;
        self.group = group;
        self.updated_at = now;
        Ok(())
    }

    pub fn rename(&mut self, name: impl Into<String>, now: DateTime<Utc>) -> Result<(), HostError> {
        self.name = DisplayName::parse(name)?;
        self.updated_at = now;
        Ok(())
    }

    pub fn add_tag(&mut self, tag: impl Into<String>, now: DateTime<Utc>) -> Result<(), HostError> {
        self.tags.insert(Tag::parse(tag)?);
        self.updated_at = now;
        Ok(())
    }

    pub fn remove_tag(&mut self, tag: &str) -> bool {
        let removed = self.tags.remove(&Tag(tag.trim().to_owned()));
        if removed {
            self.updated_at = Utc::now();
        }
        removed
    }

    /// Marks or clears the favorite flag. Only a real change moves `updated_at`.
    pub fn set_favorite(&mut self, favorite: bool, now: DateTime<Utc>) {
        if self.favorite != favorite {
            self.favorite = favorite;
            self.updated_at = now;
        }
    }

    #[must_use]
    pub const fn id(&self) -> HostId {
        self.id
    }

    #[must_use]
    pub fn name(&self) -> &str {
        self.name.as_str()
    }

    #[must_use]
    pub fn hostname(&self) -> &str {
        self.hostname.as_str()
    }

    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port.value()
    }

    #[must_use]
    pub fn username(&self) -> &str {
        self.username.as_str()
    }

    #[must_use]
    pub const fn auth(&self) -> &AuthMethod {
        &self.auth
    }

    pub fn tags(&self) -> impl Iterator<Item = &str> {
        self.tags.iter().map(Tag::as_str)
    }

    #[must_use]
    pub fn group(&self) -> Option<&str> {
        self.group.as_ref().map(GroupName::as_str)
    }

    #[must_use]
    pub const fn is_favorite(&self) -> bool {
        self.favorite
    }

    #[must_use]
    pub const fn created_at(&self) -> DateTime<Utc> {
        self.created_at
    }

    #[must_use]
    pub const fn updated_at(&self) -> DateTime<Utc> {
        self.updated_at
    }

    /// `user@host:port`, handy for logs and window titles.
    #[must_use]
    pub fn endpoint(&self) -> String {
        format!("{}@{}:{}", self.username.as_str(), self.hostname.as_str(), self.port.value())
    }
}

fn parse_tags(raw: Vec<String>) -> Result<BTreeSet<Tag>, HostError> {
    raw.into_iter().filter(|tag| !tag.trim().is_empty()).map(Tag::parse).collect()
}

fn parse_group(raw: Option<String>) -> Result<Option<GroupName>, HostError> {
    match raw {
        Some(group) if group.trim().is_empty() => Ok(None),
        Some(group) => GroupName::parse(group).map(Some),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000, 0).expect("valid timestamp")
    }

    fn new_host() -> NewHost {
        NewHost {
            name: "  Producción ".into(),
            hostname: "  SSH.Example.COM ".into(),
            port: None,
            username: " deploy ".into(),
            auth: AuthMethod::Agent,
            tags: vec!["prod".into(), "#web".into(), "prod".into()],
            group: Some("AWS".into()),
        }
    }

    #[test]
    fn creates_a_normalized_host() {
        let host = Host::create(HostId::new(), new_host(), now()).unwrap();

        assert_eq!(host.name(), "Producción");
        assert_eq!(host.hostname(), "ssh.example.com");
        assert_eq!(host.port(), 22);
        assert_eq!(host.username(), "deploy");
        assert_eq!(host.group(), Some("AWS"));
        assert_eq!(host.tags().collect::<Vec<_>>(), vec!["prod", "web"]);
        assert_eq!(host.created_at(), now());
        assert_eq!(host.updated_at(), now());
    }

    #[test]
    fn rejects_empty_name() {
        let mut input = new_host();
        input.name = "   ".into();
        assert_eq!(Host::create(HostId::new(), input, now()), Err(HostError::EmptyName));
    }

    #[test]
    fn rejects_hostname_with_spaces() {
        let mut input = new_host();
        input.hostname = "bad host".into();
        assert_eq!(Host::create(HostId::new(), input, now()), Err(HostError::InvalidHostname));
    }

    #[test]
    fn rejects_port_zero() {
        let mut input = new_host();
        input.port = Some(0);
        assert_eq!(Host::create(HostId::new(), input, now()), Err(HostError::InvalidPort));
    }

    #[test]
    fn accepts_ipv6_literals() {
        let mut input = new_host();
        input.hostname = "[::1]".into();
        let host = Host::create(HostId::new(), input, now()).unwrap();
        assert_eq!(host.hostname(), "[::1]");
    }

    #[test]
    fn create_defaults_to_not_favorite() {
        let host = Host::create(HostId::new(), new_host(), now()).unwrap();
        assert!(!host.is_favorite(), "un host nuevo no debe ser favorito");
    }

    #[test]
    fn set_favorite_updates_timestamp_only_on_change() {
        let mut host = Host::create(HostId::new(), new_host(), now()).unwrap();
        let later = now() + chrono::Duration::seconds(15);

        host.set_favorite(true, later);
        assert!(host.is_favorite());
        assert_eq!(host.updated_at(), later);

        // Setting the same value must not move the timestamp.
        host.set_favorite(true, now() + chrono::Duration::seconds(30));
        assert!(host.is_favorite());
        assert_eq!(host.updated_at(), later);

        let later_still = now() + chrono::Duration::seconds(45);
        host.set_favorite(false, later_still);
        assert!(!host.is_favorite());
        assert_eq!(host.updated_at(), later_still);
    }

    #[test]
    fn duplicate_copies_favorite_flag() {
        let mut original = Host::create(HostId::new(), new_host(), now()).unwrap();
        original.set_favorite(true, now());

        let copy = original.duplicate(HostId::new(), "Producción (copia)", now()).unwrap();
        assert!(copy.is_favorite());
    }

    #[test]
    fn restore_preserves_favorite_flag() {
        let host = Host::restore(
            HostId::new(),
            "Prod",
            "prod.example.com",
            22,
            "deploy",
            AuthMethod::Agent,
            vec!["prod".into()],
            None,
            true,
            now(),
            now(),
        )
        .unwrap();
        assert!(host.is_favorite());
    }

    #[test]
    fn apply_update_moves_updated_at_and_keeps_id() {
        let id = HostId::new();
        let mut host = Host::create(id, new_host(), now()).unwrap();
        let later = now() + chrono::Duration::seconds(30);
        host.apply_update(
            HostUpdate {
                name: "Staging".into(),
                hostname: "staging.example.com".into(),
                port: 2222,
                username: "ops".into(),
                auth: AuthMethod::PrivateKey { path: "~/.ssh/id_ed25519".into() },
                tags: vec!["stage".into()],
                group: None,
            },
            later,
        )
        .unwrap();

        assert_eq!(host.id(), id);
        assert_eq!(host.name(), "Staging");
        assert_eq!(host.port(), 2222);
        assert_eq!(host.group(), None);
        assert_eq!(host.tags().collect::<Vec<_>>(), vec!["stage"]);
        assert_eq!(host.updated_at(), later);
    }

    #[test]
    fn add_and_remove_tags() {
        let mut host = Host::create(HostId::new(), new_host(), now()).unwrap();
        host.add_tag("db", now()).unwrap();
        assert!(host.tags().any(|tag| tag == "db"));
        assert!(host.remove_tag("db"));
        assert!(!host.remove_tag("db"));
    }

    #[test]
    fn duplicate_copies_connection_data_with_new_identity() {
        let original_id = HostId::new();
        let original = Host::create(original_id, new_host(), now()).unwrap();
        let copy_id = HostId::new();
        let later = now() + chrono::Duration::seconds(60);

        let copy = original.duplicate(copy_id, "Producción (copia)", later).unwrap();

        assert_eq!(copy.id(), copy_id);
        assert_eq!(copy.name(), "Producción (copia)");
        assert_eq!(copy.hostname(), original.hostname());
        assert_eq!(copy.port(), original.port());
        assert_eq!(copy.username(), original.username());
        assert_eq!(copy.auth(), original.auth());
        assert_eq!(copy.tags().collect::<Vec<_>>(), original.tags().collect::<Vec<_>>());
        assert_eq!(copy.group(), original.group());
        assert_eq!(copy.created_at(), later);
        assert_eq!(copy.updated_at(), later);

        assert_eq!(original.id(), original_id);
        assert_eq!(original.name(), "Producción");
        assert_eq!(original.created_at(), now());
        assert_eq!(original.updated_at(), now());
    }

    #[test]
    fn duplicate_rejects_invalid_name() {
        let host = Host::create(HostId::new(), new_host(), now()).unwrap();
        assert_eq!(host.duplicate(HostId::new(), "  ", now()), Err(HostError::EmptyName));
    }

    #[test]
    fn endpoint_formats_user_host_port() {
        let host = Host::create(HostId::new(), new_host(), now()).unwrap();
        assert_eq!(host.endpoint(), "deploy@ssh.example.com:22");
    }

    #[test]
    fn host_id_roundtrips_through_string() {
        let id = HostId::new();
        let parsed: HostId = id.to_string().parse().unwrap();
        assert_eq!(parsed, id);
        assert!("nope".parse::<HostId>().is_err());
    }
}

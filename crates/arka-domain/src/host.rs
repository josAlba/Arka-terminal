use std::{collections::BTreeSet, fmt, str::FromStr};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

pub const DEFAULT_SSH_PORT: u16 = 22;
pub const MAX_DISPLAY_NAME_LEN: usize = 64;
pub const MAX_HOSTNAME_LEN: usize = 255;
pub const MAX_TAG_LEN: usize = 32;
/// Maximum number of jump hosts (hops) a connection chain may traverse.
pub const MAX_JUMP_DEPTH: usize = 3;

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
    #[error("un host no puede ser su propio jump host")]
    SelfJump,
    #[error("la cadena de jump hosts contiene un ciclo")]
    JumpCycle,
    #[error("la cadena de jump hosts supera el máximo de {MAX_JUMP_DEPTH} saltos")]
    JumpTooDeep,
    #[error("el jump host referenciado no existe")]
    JumpHostNotFound,
    #[error("el umbral de alerta debe estar entre 0 y 100")]
    InvalidAlertThreshold,
    #[error("el multiplicador de carga debe estar entre 0.1 y 10")]
    InvalidLoadMultiplier,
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

/// Per-host thresholds that trigger a metrics alert (ARK-310).
///
/// Percentages are whole numbers in `0..=100`; `load_multiplier` scales the
/// number of cores (1.0 means "load above the core count").
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AlertThresholds {
    cpu_percent: u8,
    ram_percent: u8,
    disk_percent: u8,
    load_multiplier: f32,
}

// The constructor only accepts finite multipliers in `0.1..=10`, so comparing
// two values is reflexive and `Eq` is sound.
impl Eq for AlertThresholds {}

/// Smallest accepted load multiplier.
pub const MIN_LOAD_MULTIPLIER: f32 = 0.1;
/// Largest accepted load multiplier.
pub const MAX_LOAD_MULTIPLIER: f32 = 10.0;

impl AlertThresholds {
    pub fn new(
        cpu_percent: u8,
        ram_percent: u8,
        disk_percent: u8,
        load_multiplier: f32,
    ) -> Result<Self, HostError> {
        if cpu_percent > 100 || ram_percent > 100 || disk_percent > 100 {
            return Err(HostError::InvalidAlertThreshold);
        }
        if !load_multiplier.is_finite()
            || !(MIN_LOAD_MULTIPLIER..=MAX_LOAD_MULTIPLIER).contains(&load_multiplier)
        {
            return Err(HostError::InvalidLoadMultiplier);
        }
        Ok(Self { cpu_percent, ram_percent, disk_percent, load_multiplier })
    }

    #[must_use]
    pub const fn cpu_percent(self) -> u8 {
        self.cpu_percent
    }

    #[must_use]
    pub const fn ram_percent(self) -> u8 {
        self.ram_percent
    }

    #[must_use]
    pub const fn disk_percent(self) -> u8 {
        self.disk_percent
    }

    #[must_use]
    pub const fn load_multiplier(self) -> f32 {
        self.load_multiplier
    }
}

impl Default for AlertThresholds {
    fn default() -> Self {
        Self { cpu_percent: 90, ram_percent: 90, disk_percent: 90, load_multiplier: 1.0 }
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
    /// Optional bastion used to reach this host (ProxyJump).
    pub jump_host_id: Option<HostId>,
    /// Whether an interactive shell may be opened. `false` keeps the host
    /// usable for exec-only tasks such as metrics, SFTP and forwards.
    pub shell_enabled: bool,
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
    pub jump_host_id: Option<HostId>,
    pub shell_enabled: bool,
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
    jump_host_id: Option<HostId>,
    favorite: bool,
    shell_enabled: bool,
    alert_thresholds: AlertThresholds,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl Host {
    pub fn create(id: HostId, new: NewHost, now: DateTime<Utc>) -> Result<Self, HostError> {
        if new.jump_host_id == Some(id) {
            return Err(HostError::SelfJump);
        }
        let host = Self {
            id,
            name: DisplayName::parse(new.name)?,
            hostname: Hostname::parse(new.hostname)?,
            port: Port::new(new.port.unwrap_or(DEFAULT_SSH_PORT))?,
            username: Username::parse(new.username)?,
            auth: new.auth,
            tags: parse_tags(new.tags)?,
            group: parse_group(new.group)?,
            jump_host_id: new.jump_host_id,
            favorite: false,
            shell_enabled: new.shell_enabled,
            alert_thresholds: AlertThresholds::default(),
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
        if self.jump_host_id == Some(new_id) {
            return Err(HostError::SelfJump);
        }
        Ok(Self {
            id: new_id,
            name: DisplayName::parse(new_name)?,
            hostname: self.hostname.clone(),
            port: self.port,
            username: self.username.clone(),
            auth: self.auth.clone(),
            tags: self.tags.clone(),
            group: self.group.clone(),
            jump_host_id: self.jump_host_id,
            favorite: self.favorite,
            shell_enabled: self.shell_enabled,
            alert_thresholds: self.alert_thresholds,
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
        jump_host_id: Option<HostId>,
        favorite: bool,
        shell_enabled: bool,
        alert_thresholds: AlertThresholds,
        created_at: DateTime<Utc>,
        updated_at: DateTime<Utc>,
    ) -> Result<Self, HostError> {
        if jump_host_id == Some(id) {
            return Err(HostError::SelfJump);
        }
        Ok(Self {
            id,
            name: DisplayName::parse(name)?,
            hostname: Hostname::parse(hostname)?,
            port: Port::new(port)?,
            username: Username::parse(username)?,
            auth,
            tags: parse_tags(tags)?,
            group: parse_group(group)?,
            jump_host_id,
            favorite,
            shell_enabled,
            alert_thresholds,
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
        if update.jump_host_id == Some(self.id) {
            return Err(HostError::SelfJump);
        }

        self.name = name;
        self.hostname = hostname;
        self.port = port;
        self.username = username;
        self.auth = update.auth;
        self.tags = tags;
        self.group = group;
        self.jump_host_id = update.jump_host_id;
        self.shell_enabled = update.shell_enabled;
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
    pub const fn jump_host_id(&self) -> Option<HostId> {
        self.jump_host_id
    }

    #[must_use]
    pub const fn is_favorite(&self) -> bool {
        self.favorite
    }

    /// Whether an interactive shell is allowed for this host.
    ///
    /// Exec-only hosts still support metrics, SFTP and port forwards.
    #[must_use]
    pub const fn shell_enabled(&self) -> bool {
        self.shell_enabled
    }

    /// Thresholds used to raise metrics alerts for this host (ARK-310).
    #[must_use]
    pub const fn alert_thresholds(&self) -> AlertThresholds {
        self.alert_thresholds
    }

    /// Replaces the alert thresholds. Only a real change moves `updated_at`.
    pub fn set_alert_thresholds(&mut self, thresholds: AlertThresholds, now: DateTime<Utc>) {
        if self.alert_thresholds != thresholds {
            self.alert_thresholds = thresholds;
            self.updated_at = now;
        }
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

/// Number of hops in the jump chain that starts at `start`.
///
/// `lookup` resolves each referenced host (the application/infrastructure layer
/// supplies it from the repository; the domain stays free of I/O). Returns `0`
/// when `start` has no jump host, up to [`MAX_JUMP_DEPTH`] otherwise.
///
/// # Errors
///
/// * [`HostError::SelfJump`] when a host points at itself.
/// * [`HostError::JumpCycle`] when the chain revisits a host.
/// * [`HostError::JumpTooDeep`] when it exceeds [`MAX_JUMP_DEPTH`].
/// * [`HostError::JumpHostNotFound`] when `lookup` cannot resolve a host.
pub fn jump_depth(
    start: HostId,
    lookup: impl Fn(HostId) -> Option<Host>,
) -> Result<usize, HostError> {
    let mut seen = BTreeSet::from([start]);
    let mut current = start;
    let mut depth = 0usize;

    loop {
        let host = lookup(current).ok_or(HostError::JumpHostNotFound)?;
        match host.jump_host_id() {
            None => return Ok(depth),
            Some(next) => {
                if next == current {
                    return Err(HostError::SelfJump);
                }
                if !seen.insert(next) {
                    return Err(HostError::JumpCycle);
                }
                depth += 1;
                if depth > MAX_JUMP_DEPTH {
                    return Err(HostError::JumpTooDeep);
                }
                current = next;
            }
        }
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
            jump_host_id: None,
            shell_enabled: true,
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
    fn create_allows_disabling_the_interactive_shell() {
        let mut input = new_host();
        assert!(Host::create(HostId::new(), input.clone(), now()).unwrap().shell_enabled());
        input.shell_enabled = false;
        assert!(!Host::create(HostId::new(), input, now()).unwrap().shell_enabled());
    }

    #[test]
    fn duplicate_copies_the_shell_flag() {
        let mut input = new_host();
        input.shell_enabled = false;
        let original = Host::create(HostId::new(), input, now()).unwrap();
        let copy = original.duplicate(HostId::new(), "copia", now()).unwrap();
        assert!(!copy.shell_enabled(), "el duplicado debe conservar el modo solo ejecución");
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
            None,
            true,
            true,
            AlertThresholds::default(),
            now(),
            now(),
        )
        .unwrap();
        assert!(host.is_favorite());
    }

    #[test]
    fn apply_update_toggles_the_shell_flag() {
        let mut host = Host::create(HostId::new(), new_host(), now()).unwrap();
        assert!(host.shell_enabled());
        let later = now() + chrono::Duration::seconds(5);
        host.apply_update(
            HostUpdate {
                name: "Prod".into(),
                hostname: "prod.example.com".into(),
                port: 22,
                username: "deploy".into(),
                auth: AuthMethod::Agent,
                tags: vec![],
                group: None,
                jump_host_id: None,
                shell_enabled: false,
            },
            later,
        )
        .unwrap();
        assert!(!host.shell_enabled());
        assert_eq!(host.updated_at(), later);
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
                jump_host_id: None,
                shell_enabled: true,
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

    fn host_with_jump(id: HostId, jump: Option<HostId>) -> Host {
        let mut input = new_host();
        input.jump_host_id = jump;
        Host::create(id, input, now()).unwrap()
    }

    #[test]
    fn create_persists_the_jump_host() {
        let bastion = HostId::new();
        let host = host_with_jump(HostId::new(), Some(bastion));
        assert_eq!(host.jump_host_id(), Some(bastion));
    }

    #[test]
    fn create_rejects_a_self_jump() {
        let id = HostId::new();
        let mut input = new_host();
        input.jump_host_id = Some(id);
        assert_eq!(Host::create(id, input, now()), Err(HostError::SelfJump));
    }

    #[test]
    fn update_rejects_a_self_jump_and_keeps_the_previous_chain() {
        let id = HostId::new();
        let bastion = HostId::new();
        let mut host = host_with_jump(id, Some(bastion));
        let result = host.apply_update(
            HostUpdate {
                name: "Staging".into(),
                hostname: "staging.example.com".into(),
                port: 22,
                username: "ops".into(),
                auth: AuthMethod::Agent,
                tags: vec![],
                group: None,
                jump_host_id: Some(id),
                shell_enabled: true,
            },
            now(),
        );

        assert_eq!(result, Err(HostError::SelfJump));
        assert_eq!(host.jump_host_id(), Some(bastion), "un rechazo no debe mutar el host");
    }

    #[test]
    fn duplicate_copies_the_jump_host() {
        let bastion = HostId::new();
        let original = host_with_jump(HostId::new(), Some(bastion));
        let copy = original.duplicate(HostId::new(), "copia", now()).unwrap();
        assert_eq!(copy.jump_host_id(), Some(bastion));
    }

    #[test]
    fn jump_depth_counts_hops_up_to_the_limit() {
        let a = HostId::new();
        let b = HostId::new();
        let c = HostId::new();
        let d = HostId::new();
        let chain = [
            host_with_jump(a, Some(b)),
            host_with_jump(b, Some(c)),
            host_with_jump(c, Some(d)),
            host_with_jump(d, None),
        ];
        let lookup = |id: HostId| chain.iter().find(|host| host.id() == id).cloned();

        assert_eq!(jump_depth(a, lookup), Ok(3));
    }

    #[test]
    fn jump_depth_is_zero_without_a_bastion() {
        let id = HostId::new();
        let host = host_with_jump(id, None);
        assert_eq!(jump_depth(id, |_| Some(host.clone())), Ok(0));
    }

    #[test]
    fn jump_depth_rejects_a_chain_longer_than_the_limit() {
        let ids: Vec<HostId> = (0..=MAX_JUMP_DEPTH + 1).map(|_| HostId::new()).collect();
        let chain: Vec<Host> = ids
            .iter()
            .enumerate()
            .map(|(index, id)| host_with_jump(*id, ids.get(index + 1).copied()))
            .collect();
        let lookup = |id: HostId| chain.iter().find(|host| host.id() == id).cloned();

        assert_eq!(jump_depth(ids[0], lookup), Err(HostError::JumpTooDeep));
    }

    #[test]
    fn jump_depth_rejects_a_cycle() {
        let a = HostId::new();
        let b = HostId::new();
        let chain = [host_with_jump(a, Some(b)), host_with_jump(b, Some(a))];
        let lookup = |id: HostId| chain.iter().find(|host| host.id() == id).cloned();

        assert_eq!(jump_depth(a, lookup), Err(HostError::JumpCycle));
    }

    #[test]
    fn jump_depth_rejects_a_missing_bastion() {
        let a = HostId::new();
        let host = host_with_jump(a, Some(HostId::new()));

        assert_eq!(
            jump_depth(a, |id| (id == a).then(|| host.clone())),
            Err(HostError::JumpHostNotFound)
        );
    }

    #[test]
    fn alert_thresholds_default_and_validate() {
        let defaults = AlertThresholds::default();
        assert_eq!(defaults.cpu_percent(), 90);
        assert_eq!(defaults.ram_percent(), 90);
        assert_eq!(defaults.disk_percent(), 90);
        assert!((defaults.load_multiplier() - 1.0).abs() < f32::EPSILON);

        assert!(AlertThresholds::new(101, 90, 90, 1.0).is_err());
        assert!(AlertThresholds::new(90, 90, 90, 0.0).is_err());
        assert!(AlertThresholds::new(90, 90, 90, f32::NAN).is_err());
        let custom = AlertThresholds::new(70, 80, 85, 2.0).unwrap();
        assert_eq!(custom.cpu_percent(), 70);
        assert!((custom.load_multiplier() - 2.0).abs() < f32::EPSILON);
    }

    #[test]
    fn set_alert_thresholds_moves_updated_at_only_on_change() {
        let mut host = Host::create(HostId::new(), new_host(), now()).unwrap();
        let created = host.updated_at();
        let later = now() + chrono::Duration::seconds(5);
        host.set_alert_thresholds(host.alert_thresholds(), later);
        assert_eq!(host.updated_at(), created, "sin cambios no se toca updated_at");

        let custom = AlertThresholds::new(70, 80, 85, 1.5).unwrap();
        host.set_alert_thresholds(custom, later);
        assert_eq!(host.alert_thresholds().cpu_percent(), 70);
        assert_eq!(host.updated_at(), later);
    }
}

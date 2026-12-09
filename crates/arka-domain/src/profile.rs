use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

const MAX_PROFILE_NAME_LEN: usize = 64;
const MAX_EMAIL_LEN: usize = 254;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProfileId(Uuid);

impl ProfileId {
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

impl Default for ProfileId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for ProfileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::str::FromStr for ProfileId {
    type Err = ProfileError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s).map(Self).map_err(|_| ProfileError::InvalidId(s.to_owned()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProfileError {
    #[error("el nombre del perfil no puede estar vacío")]
    EmptyName,
    #[error("el nombre del perfil no puede superar {MAX_PROFILE_NAME_LEN} caracteres")]
    NameTooLong,
    #[error("el email no es válido")]
    InvalidEmail,
    #[error("el color debe tener el formato #RRGGBB")]
    InvalidAccent,
    #[error("identificador de perfil inválido: {0}")]
    InvalidId(String),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProfileName(String);

impl ProfileName {
    pub fn parse(raw: impl Into<String>) -> Result<Self, ProfileError> {
        let value = raw.into();
        let value = value.trim();
        if value.is_empty() {
            return Err(ProfileError::EmptyName);
        }
        if value.chars().count() > MAX_PROFILE_NAME_LEN {
            return Err(ProfileError::NameTooLong);
        }
        Ok(Self(value.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProfileName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Email(String);

impl Email {
    pub fn parse(raw: impl Into<String>) -> Result<Self, ProfileError> {
        let value = raw.into();
        let value = value.trim().to_ascii_lowercase();
        if value.is_empty()
            || value.len() > MAX_EMAIL_LEN
            || value.chars().any(char::is_whitespace)
            || value.matches('@').count() != 1
        {
            return Err(ProfileError::InvalidEmail);
        }
        let (local, domain) = value.split_once('@').ok_or(ProfileError::InvalidEmail)?;
        if local.is_empty() || domain.is_empty() || !domain.contains('.') {
            return Err(ProfileError::InvalidEmail);
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Email {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Small, dependency-free RGB accent colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccentColor {
    r: u8,
    g: u8,
    b: u8,
}

impl AccentColor {
    pub const DEFAULT: Self = Self { r: 0x2d, g: 0xd4, b: 0xbf };

    pub fn parse_hex(raw: &str) -> Result<Self, ProfileError> {
        let hex = raw.trim().trim_start_matches('#');
        if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(ProfileError::InvalidAccent);
        }
        let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| ProfileError::InvalidAccent)?;
        let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| ProfileError::InvalidAccent)?;
        let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| ProfileError::InvalidAccent)?;
        Ok(Self { r, g, b })
    }

    #[must_use]
    pub const fn rgb(self) -> (u8, u8, u8) {
        (self.r, self.g, self.b)
    }

    #[must_use]
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

impl Default for AccentColor {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl fmt::Display for AccentColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Avatar shown in the profile card and next to chat messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AvatarSource {
    /// Remote Gravatar image, addressed by MD5 hash of the normalized email.
    Gravatar { hash: String },
    /// Locally rendered initials (no email configured).
    Initials,
    /// Local image path chosen by the user.
    LocalFile { path: String },
}

#[must_use]
pub fn gravatar_hash(email: &str) -> String {
    use md5::{Digest, Md5};

    let mut hasher = Md5::new();
    hasher.update(email.trim().to_ascii_lowercase().as_bytes());
    let digest = hasher.finalize();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl AvatarSource {
    #[must_use]
    pub fn gravatar_url(&self, size: u32) -> Option<String> {
        match self {
            Self::Gravatar { hash } => {
                Some(format!("https://www.gravatar.com/avatar/{hash}?d=identicon&s={size}"))
            }
            Self::Initials | Self::LocalFile { .. } => None,
        }
    }
}

/// The single user profile that owns this installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    id: ProfileId,
    name: ProfileName,
    email: Option<Email>,
    accent: AccentColor,
    avatar: AvatarSource,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl Profile {
    pub fn new(
        id: ProfileId,
        name: impl Into<String>,
        email: Option<String>,
        accent_hex: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<Self, ProfileError> {
        let name = ProfileName::parse(name)?;
        let email = match email {
            Some(email) if !email.trim().is_empty() => Some(Email::parse(email)?),
            _ => None,
        };
        let accent = match accent_hex {
            Some(hex) if !hex.trim().is_empty() => AccentColor::parse_hex(&hex)?,
            _ => AccentColor::default(),
        };
        let avatar = match &email {
            Some(email) => AvatarSource::Gravatar { hash: gravatar_hash(email.as_str()) },
            None => AvatarSource::Initials,
        };
        Ok(Self { id, name, email, accent, avatar, created_at: now, updated_at: now })
    }

    /// Rebuilds a profile from persisted data.
    #[allow(clippy::too_many_arguments)]
    pub fn restore(
        id: ProfileId,
        name: impl Into<String>,
        email: Option<String>,
        accent_hex: &str,
        avatar: AvatarSource,
        created_at: DateTime<Utc>,
        updated_at: DateTime<Utc>,
    ) -> Result<Self, ProfileError> {
        let email = match email {
            Some(email) if !email.trim().is_empty() => Some(Email::parse(email)?),
            _ => None,
        };
        Ok(Self {
            id,
            name: ProfileName::parse(name)?,
            email,
            accent: AccentColor::parse_hex(accent_hex)?,
            avatar,
            created_at,
            updated_at,
        })
    }

    pub fn update(
        &mut self,
        name: impl Into<String>,
        email: Option<String>,
        accent_hex: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<(), ProfileError> {
        let email = match email {
            Some(email) if !email.trim().is_empty() => Some(Email::parse(email)?),
            _ => None,
        };
        let accent = match accent_hex {
            Some(hex) if !hex.trim().is_empty() => AccentColor::parse_hex(&hex)?,
            _ => self.accent,
        };
        self.name = ProfileName::parse(name)?;
        self.avatar = match &email {
            Some(email) => AvatarSource::Gravatar { hash: gravatar_hash(email.as_str()) },
            None => AvatarSource::Initials,
        };
        self.email = email;
        self.accent = accent;
        self.updated_at = now;
        Ok(())
    }

    pub fn use_local_avatar(&mut self, path: impl Into<String>, now: DateTime<Utc>) {
        let path = path.into();
        if !path.trim().is_empty() {
            self.avatar = AvatarSource::LocalFile { path };
            self.updated_at = now;
        }
    }

    #[must_use]
    pub fn gravatar_url(&self, size: u32) -> Option<String> {
        self.avatar.gravatar_url(size)
    }

    #[must_use]
    pub fn initials(&self) -> String {
        let mut initials: String = self
            .name
            .as_str()
            .split_whitespace()
            .take(2)
            .filter_map(|word| word.chars().next())
            .flat_map(char::to_uppercase)
            .collect();
        if initials.is_empty() {
            initials.push('A');
        }
        initials
    }

    #[must_use]
    pub const fn id(&self) -> ProfileId {
        self.id
    }

    #[must_use]
    pub fn name(&self) -> &str {
        self.name.as_str()
    }

    #[must_use]
    pub fn email(&self) -> Option<&str> {
        self.email.as_ref().map(Email::as_str)
    }

    #[must_use]
    pub const fn accent(&self) -> AccentColor {
        self.accent
    }

    #[must_use]
    pub const fn avatar(&self) -> &AvatarSource {
        &self.avatar
    }

    #[must_use]
    pub const fn created_at(&self) -> DateTime<Utc> {
        self.created_at
    }

    #[must_use]
    pub const fn updated_at(&self) -> DateTime<Utc> {
        self.updated_at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000, 0).expect("valid timestamp")
    }

    #[test]
    fn gravatar_hash_is_md5_of_normalized_email() {
        assert_eq!(gravatar_hash("  MyEmail@Example.COM "), "60a6c20d49f49bc210ac98d7e47c74a0");
    }

    #[test]
    fn creates_profile_with_gravatar() {
        let profile = Profile::new(
            ProfileId::new(),
            "José Alba",
            Some("jose@example.com".into()),
            Some("#0ea5e9".into()),
            now(),
        )
        .unwrap();

        assert_eq!(profile.name(), "José Alba");
        assert_eq!(profile.email(), Some("jose@example.com"));
        assert_eq!(profile.accent().to_hex(), "#0ea5e9");
        assert!(profile.gravatar_url(80).unwrap().contains("gravatar.com"));
        assert!(profile.gravatar_url(80).unwrap().contains("d=identicon"));
        assert_eq!(profile.initials(), "JA");
        assert!(matches!(profile.avatar(), AvatarSource::Gravatar { .. }));
    }

    #[test]
    fn creates_profile_with_initials_when_no_email() {
        let profile = Profile::new(ProfileId::new(), "José", None, None, now()).unwrap();
        assert_eq!(profile.avatar(), &AvatarSource::Initials);
        assert_eq!(profile.gravatar_url(80), None);
        assert_eq!(profile.accent(), AccentColor::DEFAULT);
    }

    #[test]
    fn rejects_invalid_email() {
        assert_eq!(
            Profile::new(ProfileId::new(), "A", Some("nope".into()), None, now()),
            Err(ProfileError::InvalidEmail)
        );
    }

    #[test]
    fn parses_and_formats_accent_colours() {
        let accent = AccentColor::parse_hex("2dd4bf").unwrap();
        assert_eq!(accent.rgb(), (0x2d, 0xd4, 0xbf));
        assert_eq!(accent.to_hex(), "#2dd4bf");
        assert_eq!(AccentColor::parse_hex("#fff"), Err(ProfileError::InvalidAccent));
    }

    #[test]
    fn update_recomputes_avatar() {
        let mut profile = Profile::new(ProfileId::new(), "A", None, None, now()).unwrap();
        profile.update("Ana", Some("ana@example.com".into()), None, now()).unwrap();
        assert!(matches!(profile.avatar(), AvatarSource::Gravatar { .. }));
        assert!(profile.gravatar_url(200).is_some());
    }
}

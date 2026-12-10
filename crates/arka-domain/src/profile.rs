use std::{fmt, path::Path};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

const MAX_PROFILE_NAME_LEN: usize = 64;
const MAX_EMAIL_LEN: usize = 254;

/// Largest local avatar Arka will read or copy (2 MiB).
pub const MAX_AVATAR_BYTES: u64 = 2 * 1024 * 1024;

/// Image formats accepted for a local avatar (ARK-402).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AvatarFormat {
    Png,
    Jpeg,
    Webp,
    Gif,
}

impl AvatarFormat {
    /// Canonical extension used for the cached copy.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Gif => "gif",
        }
    }

    /// Detects the format from a path extension, case-insensitively.
    #[must_use]
    pub fn from_path(path: &str) -> Option<Self> {
        let extension = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            "gif" => Some(Self::Gif),
            _ => None,
        }
    }
}

/// Validates the *shape* of a local avatar path: it must be absolute and have
/// an accepted image extension.
///
/// Existence, regular-file and size checks need filesystem metadata, so the
/// caller (infrastructure or UI) collects them and uses [`validate_avatar_file`].
///
/// # Errors
///
/// Returns a Spanish [`ProfileError`] when the path is relative or the format is
/// not one of `png`, `jpg/jpeg`, `webp` or `gif`.
pub fn validate_avatar_path(path: &str) -> Result<AvatarFormat, ProfileError> {
    let path = path.trim();
    if path.is_empty() || !Path::new(path).is_absolute() {
        return Err(ProfileError::AvatarNotAbsolute);
    }
    AvatarFormat::from_path(path).ok_or(ProfileError::AvatarUnsupportedFormat)
}

/// Validates the metadata a caller read for an avatar path.
///
/// # Errors
///
/// Fails when the path is not absolute, the extension is unsupported, the
/// target is not a regular file or it exceeds [`MAX_AVATAR_BYTES`].
pub fn validate_avatar_file(
    path: &str,
    is_file: bool,
    size: u64,
) -> Result<AvatarFormat, ProfileError> {
    let format = validate_avatar_path(path)?;
    if !is_file {
        return Err(ProfileError::AvatarNotAFile);
    }
    if size > MAX_AVATAR_BYTES {
        return Err(ProfileError::AvatarTooLarge);
    }
    Ok(format)
}

#[must_use]
pub const fn avatar_size_is_valid(size: u64) -> bool {
    size <= MAX_AVATAR_BYTES
}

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
    #[error("la ruta del avatar local debe ser absoluta")]
    AvatarNotAbsolute,
    #[error("el avatar local no es un archivo regular")]
    AvatarNotAFile,
    #[error("el avatar local no puede superar 2 MiB")]
    AvatarTooLarge,
    #[error("formato de avatar no soportado (usa png, jpg, webp o gif)")]
    AvatarUnsupportedFormat,
    #[error("versión de documento de perfil no soportada: {0}")]
    UnsupportedDocumentVersion(u32),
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
    /// Resolved avatar used for rendering. It always reflects the precedence
    /// local file → Gravatar → initials.
    avatar: AvatarSource,
    /// Absolute path of the image the user picked (ARK-402).
    avatar_local: Option<String>,
    /// Cached copy under `<data_dir>/avatars/` (ARK-402/403).
    avatar_cache: Option<String>,
    /// Whether Gravatar may be contacted at all (ARK-404).
    use_gravatar: bool,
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
        Ok(Self {
            id,
            name,
            email,
            accent,
            avatar,
            avatar_local: None,
            avatar_cache: None,
            use_gravatar: true,
            created_at: now,
            updated_at: now,
        })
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
        Self::restore_with_avatar(
            id, name, email, accent_hex, avatar, None, None, true, created_at, updated_at,
        )
    }

    /// Rebuilds a profile from persisted data, including the avatar options
    /// added by migration v5. Missing (legacy) options default to "no local
    /// avatar" and "Gravatar enabled".
    #[allow(clippy::too_many_arguments)]
    pub fn restore_with_avatar(
        id: ProfileId,
        name: impl Into<String>,
        email: Option<String>,
        accent_hex: &str,
        avatar: AvatarSource,
        avatar_local: Option<String>,
        avatar_cache: Option<String>,
        use_gravatar: bool,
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
            avatar_local: avatar_local.filter(|path| !path.trim().is_empty()),
            avatar_cache: avatar_cache.filter(|path| !path.trim().is_empty()),
            use_gravatar,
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
        self.email = email;
        self.accent = accent;
        self.recompute_avatar();
        self.updated_at = now;
        Ok(())
    }

    /// Enables or disables Gravatar (ARK-404). Disabling it never deletes the
    /// email, but stops building any Gravatar URL.
    pub fn set_use_gravatar(&mut self, enabled: bool, now: DateTime<Utc>) {
        if self.use_gravatar != enabled {
            self.use_gravatar = enabled;
            self.recompute_avatar();
            self.updated_at = now;
        }
    }

    /// Sets or clears the local avatar and its cached copy (ARK-402).
    ///
    /// `path` is the file chosen by the user; `cache` is the optional copy Arka
    /// wrote under the data directory. Passing an empty or `None` path clears
    /// both fields and falls back to Gravatar or initials.
    ///
    /// # Errors
    ///
    /// Validates that the path is absolute and has a supported extension. It
    /// does not touch the filesystem (the caller reads the metadata first).
    pub fn set_local_avatar(
        &mut self,
        path: Option<String>,
        cache: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<(), ProfileError> {
        let path = path.filter(|path| !path.trim().is_empty());
        match path {
            Some(path) => {
                validate_avatar_path(&path)?;
                if let Some(cache) = cache.as_deref().filter(|cache| !cache.trim().is_empty()) {
                    validate_avatar_path(cache)?;
                }
                self.avatar_local = Some(path);
                self.avatar_cache = cache.filter(|cache| !cache.trim().is_empty());
            }
            None => {
                self.avatar_local = None;
                self.avatar_cache = None;
            }
        }
        self.recompute_avatar();
        self.updated_at = now;
        Ok(())
    }

    /// Backwards-compatible alias used by older callers: it accepts any
    /// non-empty path and stores it as a local avatar.
    pub fn use_local_avatar(&mut self, path: impl Into<String>, now: DateTime<Utc>) {
        let path = path.into();
        if !path.trim().is_empty() {
            self.avatar_local = Some(path.clone());
            self.avatar_cache = None;
            self.avatar = AvatarSource::LocalFile { path };
            self.updated_at = now;
        }
    }

    fn recompute_avatar(&mut self) {
        self.avatar = if let Some(local) = &self.avatar_local {
            AvatarSource::LocalFile {
                path: self.avatar_cache.clone().unwrap_or_else(|| local.clone()),
            }
        } else if self.use_gravatar {
            match &self.email {
                Some(email) => AvatarSource::Gravatar { hash: gravatar_hash(email.as_str()) },
                None => AvatarSource::Initials,
            }
        } else {
            AvatarSource::Initials
        };
    }

    /// Path to render: the cached copy when present, otherwise the original.
    #[must_use]
    pub fn avatar_display_path(&self) -> Option<&str> {
        self.avatar_cache
            .as_deref()
            .or(self.avatar_local.as_deref())
            .filter(|path| !path.trim().is_empty())
    }

    #[must_use]
    pub fn gravatar_url(&self, size: u32) -> Option<String> {
        if !self.use_gravatar || self.avatar_local.is_some() {
            return None;
        }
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
    pub fn avatar_local(&self) -> Option<&str> {
        self.avatar_local.as_deref()
    }

    #[must_use]
    pub fn avatar_cache(&self) -> Option<&str> {
        self.avatar_cache.as_deref()
    }

    #[must_use]
    pub const fn use_gravatar(&self) -> bool {
        self.use_gravatar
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

/// Version of the portable profile document written by ARK-412.
pub const PROFILE_DOCUMENT_VERSION: u32 = 1;

const fn gravatar_enabled_by_default() -> bool {
    true
}

/// Secret-free, versioned profile snapshot used by export/import (ARK-412).
///
/// It never carries passwords, sessions or tokens: only the public profile
/// fields the editor shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileDocument {
    pub version: u32,
    pub name: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub accent: Option<String>,
    #[serde(default)]
    pub avatar_local: Option<String>,
    #[serde(default = "gravatar_enabled_by_default")]
    pub use_gravatar: bool,
}

impl ProfileDocument {
    #[must_use]
    pub fn from_profile(profile: &Profile) -> Self {
        Self {
            version: PROFILE_DOCUMENT_VERSION,
            name: profile.name().to_owned(),
            email: profile.email().map(str::to_owned),
            accent: Some(profile.accent().to_hex()),
            avatar_local: profile.avatar_local().map(str::to_owned),
            use_gravatar: profile.use_gravatar(),
        }
    }

    /// Applies the document over an existing profile, keeping its identity and
    /// creation time.
    ///
    /// # Errors
    ///
    /// Fails on an unsupported version or any invalid public field (name,
    /// email, accent, avatar path).
    pub fn apply_to(&self, profile: &mut Profile, now: DateTime<Utc>) -> Result<(), ProfileError> {
        self.check_version()?;
        profile.update(self.name.clone(), self.email.clone(), self.accent.clone(), now)?;
        profile.set_use_gravatar(self.use_gravatar, now);
        profile.set_local_avatar(self.avatar_local.clone(), None, now)?;
        Ok(())
    }

    /// Builds a new profile from the document.
    ///
    /// # Errors
    ///
    /// Fails on an unsupported version or any invalid public field.
    pub fn into_profile(&self, id: ProfileId, now: DateTime<Utc>) -> Result<Profile, ProfileError> {
        self.check_version()?;
        let mut profile =
            Profile::new(id, self.name.clone(), self.email.clone(), self.accent.clone(), now)?;
        profile.set_use_gravatar(self.use_gravatar, now);
        profile.set_local_avatar(self.avatar_local.clone(), None, now)?;
        Ok(profile)
    }

    fn check_version(&self) -> Result<(), ProfileError> {
        if self.version == PROFILE_DOCUMENT_VERSION {
            Ok(())
        } else {
            Err(ProfileError::UnsupportedDocumentVersion(self.version))
        }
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

    #[test]
    fn local_avatar_wins_over_gravatar() {
        let mut profile =
            Profile::new(ProfileId::new(), "José", Some("jose@example.com".into()), None, now())
                .unwrap();
        profile.set_local_avatar(Some("/tmp/foto.png".into()), None, now()).unwrap();

        assert_eq!(profile.avatar_local(), Some("/tmp/foto.png"));
        assert!(matches!(profile.avatar(), AvatarSource::LocalFile { .. }));
        assert_eq!(profile.gravatar_url(200), None, "el avatar local gana a Gravatar");

        profile.set_local_avatar(None, None, now()).unwrap();
        assert_eq!(profile.avatar_local(), None);
        assert!(profile.gravatar_url(200).is_some());
    }

    #[test]
    fn disabled_gravatar_never_builds_a_url() {
        let mut profile =
            Profile::new(ProfileId::new(), "José", Some("jose@example.com".into()), None, now())
                .unwrap();
        profile.set_use_gravatar(false, now());

        assert!(!profile.use_gravatar());
        assert_eq!(profile.gravatar_url(200), None);
        assert_eq!(profile.avatar(), &AvatarSource::Initials);

        profile.set_use_gravatar(true, now());
        assert!(profile.gravatar_url(200).is_some());
    }

    #[test]
    fn local_avatar_requires_an_absolute_supported_path() {
        let mut profile = Profile::new(ProfileId::new(), "A", None, None, now()).unwrap();
        assert_eq!(
            profile.set_local_avatar(Some("foto.png".into()), None, now()),
            Err(ProfileError::AvatarNotAbsolute)
        );
        assert_eq!(
            profile.set_local_avatar(Some("/tmp/foto.bmp".into()), None, now()),
            Err(ProfileError::AvatarUnsupportedFormat)
        );
        assert!(profile.set_local_avatar(Some("/tmp/foto.webp".into()), None, now()).is_ok());
    }

    #[test]
    fn avatar_metadata_validation_checks_format_and_size() {
        assert_eq!(AvatarFormat::from_path("/tmp/a.PNG"), Some(AvatarFormat::Png));
        assert_eq!(AvatarFormat::from_path("/tmp/a.jpeg"), Some(AvatarFormat::Jpeg));
        assert_eq!(AvatarFormat::from_path("/tmp/a.bmp"), None);
        assert!(avatar_size_is_valid(MAX_AVATAR_BYTES));
        assert!(!avatar_size_is_valid(MAX_AVATAR_BYTES + 1));
        assert_eq!(
            validate_avatar_file("/tmp/a.png", false, 10),
            Err(ProfileError::AvatarNotAFile)
        );
        assert_eq!(
            validate_avatar_file("/tmp/a.png", true, MAX_AVATAR_BYTES + 1),
            Err(ProfileError::AvatarTooLarge)
        );
        assert!(validate_avatar_file("/tmp/a.gif", true, 10).is_ok());
    }

    #[test]
    fn profile_document_roundtrips_public_fields() {
        let mut profile = Profile::new(
            ProfileId::new(),
            "José Alba",
            Some("jose@example.com".into()),
            Some("#0ea5e9".into()),
            now(),
        )
        .unwrap();
        profile
            .set_local_avatar(Some("/tmp/foto.jpg".into()), Some("/data/a.jpg".into()), now())
            .unwrap();
        profile.set_use_gravatar(false, now());

        let document = ProfileDocument::from_profile(&profile);
        assert_eq!(document.version, PROFILE_DOCUMENT_VERSION);
        assert_eq!(document.avatar_local.as_deref(), Some("/tmp/foto.jpg"));
        assert!(!document.use_gravatar);

        let rebuilt = document.into_profile(ProfileId::new(), now()).unwrap();
        assert_eq!(rebuilt.name(), "José Alba");
        assert_eq!(rebuilt.email(), Some("jose@example.com"));
        assert_eq!(rebuilt.accent().to_hex(), "#0ea5e9");
        assert_eq!(rebuilt.avatar_local(), Some("/tmp/foto.jpg"));
        assert!(!rebuilt.use_gravatar());
    }

    #[test]
    fn profile_document_rejects_unknown_version_and_invalid_fields() {
        let mut document = ProfileDocument {
            version: 99,
            name: "A".into(),
            email: None,
            accent: None,
            avatar_local: None,
            use_gravatar: true,
        };
        assert_eq!(
            document.into_profile(ProfileId::new(), now()),
            Err(ProfileError::UnsupportedDocumentVersion(99))
        );

        document.version = PROFILE_DOCUMENT_VERSION;
        document.name = "   ".into();
        assert_eq!(document.into_profile(ProfileId::new(), now()), Err(ProfileError::EmptyName));

        document.name = "A".into();
        document.avatar_local = Some("relative.png".into());
        assert_eq!(
            document.into_profile(ProfileId::new(), now()),
            Err(ProfileError::AvatarNotAbsolute)
        );
    }
}

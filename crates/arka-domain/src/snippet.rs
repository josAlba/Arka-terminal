use std::{fmt, str::FromStr};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

pub const MAX_SNIPPET_NAME_LEN: usize = 80;
pub const MAX_SNIPPET_COMMAND_LEN: usize = 4000;

/// Errors raised while validating reusable command snippets.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SnippetError {
    #[error("el nombre del snippet no puede estar vacío")]
    EmptyName,
    #[error("el nombre del snippet no puede superar {MAX_SNIPPET_NAME_LEN} caracteres")]
    NameTooLong,
    #[error("el comando del snippet no puede estar vacío")]
    EmptyCommand,
    #[error("el comando del snippet no puede superar {MAX_SNIPPET_COMMAND_LEN} caracteres")]
    CommandTooLong,
    #[error("identificador de snippet inválido: {0}")]
    InvalidId(String),
}

/// Strongly typed snippet identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SnippetId(Uuid);

impl SnippetId {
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

impl Default for SnippetId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for SnippetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for SnippetId {
    type Err = SnippetError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s).map(Self).map_err(|_| SnippetError::InvalidId(s.to_owned()))
    }
}

/// Human friendly snippet name ("Desplegar staging", ...).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SnippetName(String);

impl SnippetName {
    pub fn parse(raw: impl Into<String>) -> Result<Self, SnippetError> {
        let value = raw.into();
        let value = value.trim();
        if value.is_empty() {
            return Err(SnippetError::EmptyName);
        }
        if value.chars().count() > MAX_SNIPPET_NAME_LEN {
            return Err(SnippetError::NameTooLong);
        }
        Ok(Self(value.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SnippetName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Command text ready to be inserted into a terminal composer.
///
/// The text is preserved as typed (trailing newlines included); only an
/// entirely blank value is rejected.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SnippetCommand(String);

impl SnippetCommand {
    pub fn parse(raw: impl Into<String>) -> Result<Self, SnippetError> {
        let value = raw.into();
        if value.trim().is_empty() {
            return Err(SnippetError::EmptyCommand);
        }
        if value.chars().count() > MAX_SNIPPET_COMMAND_LEN {
            return Err(SnippetError::CommandTooLong);
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SnippetCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Aggregate root: a reusable command with a name and optional tags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    id: SnippetId,
    name: SnippetName,
    command: SnippetCommand,
    tags: Vec<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl Snippet {
    pub fn create(
        id: SnippetId,
        name: impl Into<String>,
        command: impl Into<String>,
        tags: Vec<String>,
        now: DateTime<Utc>,
    ) -> Result<Self, SnippetError> {
        Ok(Self {
            id,
            name: SnippetName::parse(name)?,
            command: SnippetCommand::parse(command)?,
            tags: normalize_tags(tags),
            created_at: now,
            updated_at: now,
        })
    }

    /// Rebuilds a snippet from persisted data without generating a new identity.
    pub fn restore(
        id: SnippetId,
        name: impl Into<String>,
        command: impl Into<String>,
        tags: Vec<String>,
        created_at: DateTime<Utc>,
        updated_at: DateTime<Utc>,
    ) -> Result<Self, SnippetError> {
        Ok(Self {
            id,
            name: SnippetName::parse(name)?,
            command: SnippetCommand::parse(command)?,
            tags: normalize_tags(tags),
            created_at,
            updated_at,
        })
    }

    pub fn apply_update(
        &mut self,
        name: impl Into<String>,
        command: impl Into<String>,
        tags: Vec<String>,
        now: DateTime<Utc>,
    ) -> Result<(), SnippetError> {
        let name = SnippetName::parse(name)?;
        let command = SnippetCommand::parse(command)?;
        let tags = normalize_tags(tags);

        self.name = name;
        self.command = command;
        self.tags = tags;
        self.updated_at = now;
        Ok(())
    }

    #[must_use]
    pub const fn id(&self) -> SnippetId {
        self.id
    }

    #[must_use]
    pub fn name(&self) -> &str {
        self.name.as_str()
    }

    #[must_use]
    pub fn command(&self) -> &str {
        self.command.as_str()
    }

    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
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

/// Trims, strips a leading `#`, drops blanks, sorts and dedups tags.
fn normalize_tags(raw: Vec<String>) -> Vec<String> {
    let mut tags: Vec<String> = raw
        .into_iter()
        .map(|tag| tag.trim().trim_start_matches('#').to_owned())
        .filter(|tag| !tag.is_empty())
        .collect();
    tags.sort();
    tags.dedup();
    tags
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000, 0).expect("valid timestamp")
    }

    fn snippet() -> Snippet {
        Snippet::create(
            SnippetId::new(),
            "  Desplegar staging ",
            "  kubectl rollout restart deploy/api  ",
            vec!["k8s".into(), "#prod".into(), "prod".into()],
            now(),
        )
        .expect("valid snippet")
    }

    #[test]
    fn creates_a_normalized_snippet() {
        let snippet = snippet();

        assert_eq!(snippet.name(), "Desplegar staging");
        assert_eq!(snippet.command(), "  kubectl rollout restart deploy/api  ");
        assert_eq!(snippet.tags(), &["k8s".to_owned(), "prod".to_owned()]);
        assert_eq!(snippet.created_at(), now());
        assert_eq!(snippet.updated_at(), now());
    }

    #[test]
    fn rejects_blank_name() {
        let result = Snippet::create(SnippetId::new(), "   ", "ls", vec![], now());
        assert_eq!(result, Err(SnippetError::EmptyName));
    }

    #[test]
    fn rejects_name_over_the_limit() {
        let name = "x".repeat(MAX_SNIPPET_NAME_LEN + 1);
        let result = Snippet::create(SnippetId::new(), name, "ls", vec![], now());
        assert_eq!(result, Err(SnippetError::NameTooLong));
    }

    #[test]
    fn accepts_name_at_the_limit() {
        let name = "x".repeat(MAX_SNIPPET_NAME_LEN);
        let snippet = Snippet::create(SnippetId::new(), name, "ls", vec![], now()).unwrap();
        assert_eq!(snippet.name().len(), MAX_SNIPPET_NAME_LEN);
    }

    #[test]
    fn rejects_blank_command() {
        let result = Snippet::create(SnippetId::new(), "Listar", "  \n\t ", vec![], now());
        assert_eq!(result, Err(SnippetError::EmptyCommand));
    }

    #[test]
    fn rejects_command_over_the_limit() {
        let command = "x".repeat(MAX_SNIPPET_COMMAND_LEN + 1);
        let result = Snippet::create(SnippetId::new(), "Largo", command, vec![], now());
        assert_eq!(result, Err(SnippetError::CommandTooLong));
    }

    #[test]
    fn apply_update_moves_updated_at_and_keeps_id() {
        let id = SnippetId::new();
        let mut snippet = Snippet::create(id, "Listar", "ls", vec!["git".into()], now()).unwrap();
        let later = now() + chrono::Duration::seconds(30);

        snippet
            .apply_update("Listar todo", "ls -la", vec!["#git".into(), " shell ".into()], later)
            .unwrap();

        assert_eq!(snippet.id(), id);
        assert_eq!(snippet.name(), "Listar todo");
        assert_eq!(snippet.command(), "ls -la");
        assert_eq!(snippet.tags(), &["git".to_owned(), "shell".to_owned()]);
        assert_eq!(snippet.created_at(), now());
        assert_eq!(snippet.updated_at(), later);
    }

    #[test]
    fn failed_update_keeps_the_previous_values() {
        let mut snippet = snippet();
        let before = snippet.clone();
        let later = now() + chrono::Duration::seconds(10);

        let result = snippet.apply_update(" ", "pwd", vec![], later);

        assert_eq!(result, Err(SnippetError::EmptyName));
        assert_eq!(snippet, before);
    }

    #[test]
    fn restore_preserves_timestamps_and_id() {
        let id = SnippetId::new();
        let created = now();
        let updated = now() + chrono::Duration::seconds(60);

        let snippet =
            Snippet::restore(id, "Prod", "deploy", vec!["ops".into()], created, updated).unwrap();

        assert_eq!(snippet.id(), id);
        assert_eq!(snippet.created_at(), created);
        assert_eq!(snippet.updated_at(), updated);
        assert_eq!(snippet.tags(), &["ops".to_owned()]);
    }

    #[test]
    fn snippet_id_roundtrips_through_string() {
        let id = SnippetId::new();
        let parsed: SnippetId = id.to_string().parse().unwrap();
        assert_eq!(parsed, id);
        assert!("nope".parse::<SnippetId>().is_err());
    }
}

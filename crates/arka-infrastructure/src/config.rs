//! JSON configuration file.
//!
//! Arka reads an optional `config.json` from the data directory. Every field is
//! optional and unknown keys are ignored, so a partial file only overrides the
//! values it mentions. Precedence is always:
//!
//! `environment variable` > `config.json` > built-in default.
//!
//! The file is read before [`ResolvedConfig::data_dir`] is applied, which means
//! it lives in the *base* data directory: `$ARKA_DATA_DIR/config.json` when the
//! environment overrides the directory, otherwise the per-user directory
//! (`~/.local/share/arka/config.json` on Linux). A `data_dir` field in the file
//! moves the database and secrets, but the file itself is not read from the new
//! location. Portable mode resolves to `./arka-data` under the current working
//! directory.

use std::{
    env,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::paths::default_data_dir;

/// Name of the configuration file inside the data directory.
pub const CONFIG_FILE_NAME: &str = "config.json";

/// Directory created next to the working directory in portable mode.
pub const PORTABLE_DIR_NAME: &str = "arka-data";

/// Metrics polling interval used when neither the file nor the environment
/// sets one. It matches the historical hard-coded value in the UI.
pub const DEFAULT_METRICS_INTERVAL_SECONDS: u64 = 2;

/// Lower bound accepted for `metrics_interval_seconds`.
pub const MIN_METRICS_INTERVAL_SECONDS: u64 = 1;

/// Upper bound accepted for `metrics_interval_seconds`.
pub const MAX_METRICS_INTERVAL_SECONDS: u64 = 300;

const DATA_DIR_ENV: &str = "ARKA_DATA_DIR";
const PORTABLE_ENV: &str = "ARKA_PORTABLE";
const SSH_POLICY_ENV: &str = "ARKA_SSH_HOST_KEY_POLICY";

/// Deserialized shape of `config.json`.
///
/// All fields are optional and unknown keys are ignored, so the file can stay
/// small and forward-compatible. Values are validated after parsing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ArkaConfig {
    /// `tofu`, `strict` or `insecure`.
    pub ssh_host_key_policy: Option<String>,
    /// Metrics poll interval in seconds; clamped to `1..=300`.
    pub metrics_interval_seconds: Option<u64>,
    /// Days of terminal session history to keep; `0` keeps it forever.
    pub history_retention_days: Option<u32>,
    /// Keep data in `./arka-data` instead of the per-user directory.
    pub portable: Option<bool>,
    /// Explicit data directory. Ignored when `ARKA_DATA_DIR` is set.
    pub data_dir: Option<String>,
    /// `"passphrase"` enables at-rest encryption of the `secrets.json`
    /// fallback. The passphrase itself is never stored here; it comes from
    /// `ARKA_SECRETS_PASSPHRASE` or `ARKA_SECRETS_PASSPHRASE_FILE`.
    pub secrets_encryption: Option<String>,
    /// `"sqlcipher"` enables SQLCipher at-rest encryption of the database.
    /// It shares the passphrase with `secrets_encryption`, which is never
    /// stored here.
    pub database_encryption: Option<String>,
    /// `"local"` writes local crash reports under `<data_dir>/crashes/`.
    /// Anything else leaves crash reports disabled.
    pub crash_reports: Option<String>,
    /// Opt-in local counters in `<data_dir>/telemetry.json`. There is no
    /// network transport: enabling it never sends anything anywhere.
    pub telemetry: Option<bool>,
    /// `"auto"` writes generated bash/zsh startup files that add the OSC 7 and
    /// OSC 133 snippet to local terminals. `None` (the default) leaves the
    /// user's shell untouched. It never affects remote shells.
    pub shell_integration: Option<String>,
    /// Signed update manifest URL. When set together with the public key,
    /// Arka can check for updates (ARK-804).
    pub update_manifest_url: Option<String>,
    /// Base64 Ed25519 public key used to verify the update manifest.
    pub update_public_key: Option<String>,
    /// External speech-to-text command (ARK-515). It must print the
    /// transcription to stdout; Arka never records or uploads audio itself.
    pub voice_command: Option<String>,
}

/// Environment values that take precedence over `config.json`.
///
/// The raw strings are parsed by [`resolve_with`], which keeps the precedence
/// rules testable without mutating the process environment.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnvOverrides<'a> {
    pub data_dir: Option<&'a str>,
    pub portable: Option<&'a str>,
    pub ssh_host_key_policy: Option<&'a str>,
}

/// Effective configuration after merging the environment, the file and the
/// defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfig {
    /// Normalized policy (`tofu`, `strict` or `insecure`), if configured.
    pub ssh_host_key_policy: Option<String>,
    /// Effective metrics interval, always inside `1..=300`.
    pub metrics_interval_seconds: u64,
    /// Days of terminal history to keep; `0` means keep forever.
    pub history_retention_days: u32,
    /// Whether data lives in `./arka-data` because portable mode was selected.
    pub portable: bool,
    /// Data directory used for the database, secrets and vault export.
    pub data_dir: PathBuf,
    /// Whether `secrets.json` must be encrypted at rest. Only `"passphrase"`
    /// enables it; the passphrase is read from the environment at bootstrap.
    pub secrets_encryption: bool,
    /// Whether the database must be encrypted at rest with SQLCipher. Only
    /// `"sqlcipher"` enables it; it shares the passphrase with
    /// `secrets_encryption`.
    pub database_encryption: bool,
    /// Whether crashes are written to `<data_dir>/crashes/`. Local only.
    pub crash_reports: bool,
    /// Whether local counters are updated in `<data_dir>/telemetry.json`.
    /// Always local: no endpoint, no network.
    pub telemetry: bool,
    /// Whether generated bash/zsh startup files add the OSC 7/133 snippet to
    /// local terminals. Only `"auto"` enables it; remote shells are untouched.
    pub shell_integration: bool,
    /// Signed update manifest URL, if configured.
    pub update_manifest_url: Option<String>,
    /// Base64 Ed25519 public key, if configured.
    pub update_public_key: Option<String>,
    /// External speech-to-text command, if configured.
    pub voice_command: Option<String>,
    /// Path of the file that was read successfully, if any.
    pub source: Option<PathBuf>,
    /// Non-fatal problems, in Spanish, ready to show in the UI.
    pub warnings: Vec<String>,
}

/// Resolves the configuration from the process environment and the default
/// data directory.
#[must_use]
pub fn resolve() -> ResolvedConfig {
    let data_dir = env::var(DATA_DIR_ENV).ok();
    let portable = env::var(PORTABLE_ENV).ok();
    let policy = env::var(SSH_POLICY_ENV).ok();
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    resolve_with(
        EnvOverrides {
            data_dir: data_dir.as_deref(),
            portable: portable.as_deref(),
            ssh_host_key_policy: policy.as_deref(),
        },
        &default_data_dir(),
        &cwd,
    )
}

/// Resolves the configuration with explicit environment values and paths.
///
/// `default_base` is where `config.json` is looked up when no environment data
/// directory is set; `cwd` anchors portable mode.
#[must_use]
pub fn resolve_with(
    overrides: EnvOverrides<'_>,
    default_base: &Path,
    cwd: &Path,
) -> ResolvedConfig {
    let env_data_dir = trimmed(overrides.data_dir);
    let base = env_data_dir.map_or_else(|| default_base.to_path_buf(), PathBuf::from);
    let config_path = base.join(CONFIG_FILE_NAME);
    let (config, warnings, source) = read_config(&config_path);
    let mut warnings = warnings;

    let env_portable = overrides.portable.is_some_and(portable_truthy);
    let portable_requested = env_portable || config.portable == Some(true);
    let portable_dir = cwd.join(PORTABLE_DIR_NAME);
    let configured_dir = trimmed(config.data_dir.as_deref());

    let data_dir = if let Some(raw) = env_data_dir {
        PathBuf::from(raw)
    } else if let Some(raw) = configured_dir {
        PathBuf::from(raw)
    } else if portable_requested {
        portable_dir.clone()
    } else {
        default_base.to_path_buf()
    };
    let portable = portable_requested && data_dir == portable_dir;

    let ssh_host_key_policy = if let Some(raw) = overrides.ssh_host_key_policy {
        normalize_policy(raw, SSH_POLICY_ENV, &mut warnings)
    } else if let Some(raw) = config.ssh_host_key_policy.as_deref() {
        normalize_policy(raw, CONFIG_FILE_NAME, &mut warnings)
    } else {
        None
    };

    let secrets_encryption =
        normalize_secrets_encryption(config.secrets_encryption.as_deref(), &mut warnings);
    let database_encryption =
        normalize_database_encryption(config.database_encryption.as_deref(), &mut warnings);
    let crash_reports = normalize_crash_reports(config.crash_reports.as_deref(), &mut warnings);
    let telemetry = config.telemetry.unwrap_or(false);
    let shell_integration =
        normalize_shell_integration(config.shell_integration.as_deref(), &mut warnings);

    let raw_metrics = config.metrics_interval_seconds.unwrap_or(DEFAULT_METRICS_INTERVAL_SECONDS);
    let metrics_interval_seconds =
        raw_metrics.clamp(MIN_METRICS_INTERVAL_SECONDS, MAX_METRICS_INTERVAL_SECONDS);
    if metrics_interval_seconds != raw_metrics {
        warnings.push(format!(
            "metrics_interval_seconds={raw_metrics} está fuera del rango permitido; se usará \
             {metrics_interval_seconds} (entre {MIN_METRICS_INTERVAL_SECONDS} y \
             {MAX_METRICS_INTERVAL_SECONDS})."
        ));
    }

    ResolvedConfig {
        ssh_host_key_policy,
        metrics_interval_seconds,
        history_retention_days: config.history_retention_days.unwrap_or(0),
        portable,
        data_dir,
        secrets_encryption,
        database_encryption,
        crash_reports,
        telemetry,
        shell_integration,
        update_manifest_url: config
            .update_manifest_url
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty()),
        update_public_key: config
            .update_public_key
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty()),
        voice_command: config
            .voice_command
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty()),
        source,
        warnings,
    }
}

/// Only `"auto"` enables the opt-in bash/zsh integration. Anything else warns
/// and leaves the user's shell untouched, so a typo never changes how the local
/// terminal starts.
fn normalize_shell_integration(raw: Option<&str>, warnings: &mut Vec<String>) -> bool {
    match raw.map(str::trim) {
        None | Some("") => false,
        Some(value) if value.eq_ignore_ascii_case("auto") => true,
        Some(other) => {
            warnings.push(format!(
                "valor inválido para shell_integration en {CONFIG_FILE_NAME}: '{other}' (use \
                 \"auto\"); se desactiva la integración automática del shell local."
            ));
            false
        }
    }
}

/// Only `"local"` is supported: it writes crash reports under the data
/// directory. Anything else warns and leaves the reporter disabled, so an
/// unknown value never turns on an upload path that does not exist.
fn normalize_crash_reports(raw: Option<&str>, warnings: &mut Vec<String>) -> bool {
    match raw.map(str::trim) {
        None | Some("") => false,
        Some(value) if value.eq_ignore_ascii_case("local") => true,
        Some(other) => {
            warnings.push(format!(
                "valor inválido para crash_reports en {CONFIG_FILE_NAME}: '{other}' (use \
                 \"local\"); se desactivan los informes de fallo."
            ));
            false
        }
    }
}

/// Only the `"passphrase"` strategy is supported: it turns on the encrypted
/// envelope and lets the passphrase come from the environment. Anything else
/// warns and leaves encryption disabled.
fn normalize_secrets_encryption(raw: Option<&str>, warnings: &mut Vec<String>) -> bool {
    match raw.map(str::trim) {
        None | Some("") => false,
        Some(value) if value.eq_ignore_ascii_case("passphrase") => true,
        Some(other) => {
            warnings.push(format!(
                "valor inválido para secrets_encryption en {CONFIG_FILE_NAME}: '{other}' (use \
                 \"passphrase\"); se desactiva el cifrado de secrets.json."
            ));
            false
        }
    }
}

/// Only the `"sqlcipher"` strategy is supported: it encrypts the database with
/// the same passphrase used for `secrets.json`. Anything else warns and leaves
/// database encryption disabled.
fn normalize_database_encryption(raw: Option<&str>, warnings: &mut Vec<String>) -> bool {
    match raw.map(str::trim) {
        None | Some("") => false,
        Some(value) if value.eq_ignore_ascii_case("sqlcipher") => true,
        Some(other) => {
            warnings.push(format!(
                "valor inválido para database_encryption en {CONFIG_FILE_NAME}: '{other}' (use \
                 \"sqlcipher\"); se desactiva el cifrado de la base de datos."
            ));
            false
        }
    }
}

/// Reads the file, returning the parsed config, any warnings and its path when
/// the read succeeded. A missing file is normal and produces no warning.
fn read_config(path: &Path) -> (ArkaConfig, Vec<String>, Option<PathBuf>) {
    match std::fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<ArkaConfig>(&raw) {
            Ok(config) => (config, Vec::new(), Some(path.to_path_buf())),
            Err(error) => (
                ArkaConfig::default(),
                vec![format!(
                    "{} no es JSON válido ({error}); se usarán los valores por defecto.",
                    path.display()
                )],
                None,
            ),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            (ArkaConfig::default(), Vec::new(), None)
        }
        Err(error) => (
            ArkaConfig::default(),
            vec![format!(
                "no se pudo leer {} ({error}); se usarán los valores por defecto.",
                path.display()
            )],
            None,
        ),
    }
}

/// Normalizes a host-key policy name, warning about invalid values.
fn normalize_policy(raw: &str, origin: &str, warnings: &mut Vec<String>) -> Option<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "strict" => Some("strict".to_owned()),
        "tofu" => Some("tofu".to_owned()),
        "insecure" => Some("insecure".to_owned()),
        other => {
            warnings.push(format!(
                "valor inválido para ssh_host_key_policy en {origin}: '{other}' (use strict, tofu \
                 o insecure); se usará el valor por defecto 'tofu'."
            ));
            None
        }
    }
}

fn portable_truthy(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

fn trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_root(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("arka-config-{label}-{}-{serial}", std::process::id()))
    }

    fn with_config(label: &str, json: &str) -> (PathBuf, PathBuf) {
        let base = temp_root(label);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join(CONFIG_FILE_NAME), json).unwrap();
        let cwd = base.join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        (base, cwd)
    }

    fn default_overrides() -> EnvOverrides<'static> {
        EnvOverrides::default()
    }

    #[test]
    fn missing_file_keeps_defaults() {
        let base = temp_root("missing");
        let cwd = temp_root("missing-cwd");

        let config = resolve_with(default_overrides(), &base, &cwd);

        assert_eq!(config.data_dir, base, "sin configuración se usa el directorio base");
        assert_eq!(config.metrics_interval_seconds, DEFAULT_METRICS_INTERVAL_SECONDS);
        assert_eq!(config.history_retention_days, 0, "0 significa conservar siempre");
        assert_eq!(config.ssh_host_key_policy, None);
        assert!(!config.portable);
        assert!(!config.secrets_encryption, "el cifrado está desactivado por defecto");
        assert!(!config.database_encryption, "el cifrado de la DB está desactivado por defecto");
        assert!(!config.shell_integration, "la integración del shell está apagada por defecto");
        assert_eq!(config.source, None);
        assert!(config.warnings.is_empty());
    }

    #[test]
    fn database_encryption_accepts_sqlcipher_case_insensitive() {
        let (base, cwd) =
            with_config("database-encryption", r#"{"database_encryption": "SQLCipher"}"#);

        let config = resolve_with(default_overrides(), &base, &cwd);

        assert!(config.database_encryption);
        assert!(config.warnings.is_empty());
    }

    #[test]
    fn invalid_database_encryption_warns_and_stays_disabled() {
        let (base, cwd) =
            with_config("database-encryption-bad", r#"{"database_encryption": "aes"}"#);

        let config = resolve_with(default_overrides(), &base, &cwd);

        assert!(!config.database_encryption);
        assert_eq!(config.warnings.len(), 1);
        assert!(config.warnings[0].contains("database_encryption"));
        assert!(config.warnings[0].contains("sqlcipher"));
    }

    #[test]
    fn secrets_encryption_accepts_only_passphrase() {
        let (base, cwd) =
            with_config("secrets-encryption", r#"{"secrets_encryption": "passphrase"}"#);

        let config = resolve_with(default_overrides(), &base, &cwd);

        assert!(config.secrets_encryption);
        assert!(config.warnings.is_empty());
    }

    #[test]
    fn invalid_secrets_encryption_warns_and_stays_disabled() {
        let (base, cwd) = with_config("secrets-encryption-bad", r#"{"secrets_encryption": "aes"}"#);

        let config = resolve_with(default_overrides(), &base, &cwd);

        assert!(!config.secrets_encryption);
        assert_eq!(config.warnings.len(), 1);
        assert!(config.warnings[0].contains("secrets_encryption"));
        assert!(config.warnings[0].contains("passphrase"));
    }

    #[test]
    fn file_values_override_defaults() {
        let (base, cwd) = with_config(
            "values",
            r#"{
                "ssh_host_key_policy": "STRICT",
                "metrics_interval_seconds": 10,
                "history_retention_days": 45,
                "portable": false,
                "data_dir": "/var/lib/arka-test"
            }"#,
        );

        let config = resolve_with(default_overrides(), &base, &cwd);

        assert_eq!(config.ssh_host_key_policy.as_deref(), Some("strict"));
        assert_eq!(config.metrics_interval_seconds, 10);
        assert_eq!(config.history_retention_days, 45);
        assert_eq!(config.data_dir, PathBuf::from("/var/lib/arka-test"));
        assert_eq!(config.source, Some(base.join(CONFIG_FILE_NAME)));
        assert!(!config.portable);
        assert!(
            config.warnings.is_empty(),
            "una config válida no debe avisar: {:?}",
            config.warnings
        );
    }

    #[test]
    fn environment_wins_over_the_file() {
        let (base, cwd) = with_config(
            "precedence",
            r#"{
                "ssh_host_key_policy": "strict",
                "data_dir": "/from/config",
                "portable": false
            }"#,
        );
        let env_dir = temp_root("precedence-env");

        let config = resolve_with(
            EnvOverrides {
                data_dir: Some(env_dir.to_str().unwrap()),
                portable: Some("1"),
                ssh_host_key_policy: Some("insecure"),
            },
            &base,
            &cwd,
        );

        assert_eq!(config.data_dir, env_dir, "ARKA_DATA_DIR gana al archivo");
        assert_eq!(config.ssh_host_key_policy.as_deref(), Some("insecure"));
        assert!(!config.portable, "el directorio explícito gana al modo portable");
    }

    #[test]
    fn data_dir_in_file_is_ignored_when_the_environment_sets_one() {
        let (base, cwd) =
            with_config("env-ignores", r#"{"data_dir": "/from/config", "portable": true}"#);
        let env_dir = temp_root("env-ignores-dir");

        let config = resolve_with(
            EnvOverrides { data_dir: Some(env_dir.to_str().unwrap()), ..EnvOverrides::default() },
            &base,
            &cwd,
        );

        assert_eq!(config.data_dir, env_dir);
        assert!(!config.portable);
    }

    #[test]
    fn malformed_json_warns_and_uses_defaults() {
        let (base, cwd) = with_config("malformed", "{ esto no es JSON ");

        let config = resolve_with(default_overrides(), &base, &cwd);

        assert_eq!(config.data_dir, base);
        assert_eq!(config.metrics_interval_seconds, DEFAULT_METRICS_INTERVAL_SECONDS);
        assert_eq!(config.history_retention_days, 0);
        assert_eq!(config.source, None);
        assert_eq!(config.warnings.len(), 1);
        assert!(config.warnings[0].contains("JSON"), "el aviso debe nombrar el JSON");
        assert!(config.warnings[0].contains("config.json"));
        assert!(config.warnings[0].contains("por defecto"));
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let (base, cwd) = with_config(
            "unknown",
            r#"{"metrics_interval_seconds": 5, "future_option": {"nested": true}}"#,
        );

        let config = resolve_with(default_overrides(), &base, &cwd);

        assert_eq!(config.metrics_interval_seconds, 5);
        assert!(config.warnings.is_empty(), "las claves desconocidas no deben avisar");
    }

    #[test]
    fn metrics_interval_is_clamped_to_the_supported_range() {
        let (low_base, low_cwd) = with_config("clamp-low", r#"{"metrics_interval_seconds": 0}"#);
        let low = resolve_with(default_overrides(), &low_base, &low_cwd);
        assert_eq!(low.metrics_interval_seconds, MIN_METRICS_INTERVAL_SECONDS);
        assert_eq!(low.warnings.len(), 1);
        assert!(low.warnings[0].contains("fuera del rango"));

        let (high_base, high_cwd) =
            with_config("clamp-high", r#"{"metrics_interval_seconds": 9999}"#);
        let high = resolve_with(default_overrides(), &high_base, &high_cwd);
        assert_eq!(high.metrics_interval_seconds, MAX_METRICS_INTERVAL_SECONDS);
        assert_eq!(high.warnings.len(), 1);
    }

    #[test]
    fn invalid_policy_falls_back_to_the_default_and_warns() {
        let (base, cwd) = with_config("policy", r#"{"ssh_host_key_policy": "yolo"}"#);

        let config = resolve_with(default_overrides(), &base, &cwd);

        assert_eq!(config.ssh_host_key_policy, None, "tofu es el default implícito");
        assert_eq!(config.warnings.len(), 1);
        assert!(config.warnings[0].contains("ssh_host_key_policy"));
        assert!(config.warnings[0].contains("yolo"));
    }

    #[test]
    fn portable_from_file_uses_the_working_directory() {
        let (base, cwd) = with_config("portable", r#"{"portable": true}"#);

        let config = resolve_with(default_overrides(), &base, &cwd);

        assert!(config.portable);
        assert_eq!(config.data_dir, cwd.join(PORTABLE_DIR_NAME));
    }

    #[test]
    fn portable_from_environment_uses_the_working_directory() {
        let base = temp_root("portable-env");
        let cwd = temp_root("portable-env-cwd");

        let config = resolve_with(
            EnvOverrides { portable: Some("true"), ..EnvOverrides::default() },
            &base,
            &cwd,
        );

        assert!(config.portable);
        assert_eq!(config.data_dir, cwd.join(PORTABLE_DIR_NAME));
    }

    #[test]
    fn explicit_data_dir_beats_portable_mode() {
        let (base, cwd) =
            with_config("portable-vs-dir", r#"{"portable": true, "data_dir": "/opt/arka"}"#);

        let config = resolve_with(default_overrides(), &base, &cwd);

        assert_eq!(config.data_dir, PathBuf::from("/opt/arka"));
        assert!(!config.portable, "portable solo aplica cuando se elige ./arka-data");
    }

    #[test]
    fn portable_truthy_accepts_common_values() {
        for value in ["1", "true", "TRUE", "yes", "on", " true "] {
            assert!(portable_truthy(value), "{value} debería activar el modo portable");
        }
        for value in ["", "0", "false", "no", "off"] {
            assert!(!portable_truthy(value), "{value} no debería activar el modo portable");
        }
    }

    #[test]
    fn crash_reports_and_telemetry_are_off_by_default() {
        let base = temp_root("diagnostics-default");
        let cwd = temp_root("diagnostics-default-cwd");

        let config = resolve_with(default_overrides(), &base, &cwd);

        assert!(!config.crash_reports, "los informes de fallo deben estar apagados por defecto");
        assert!(!config.telemetry, "la telemetría debe estar apagada por defecto");
        assert!(config.warnings.is_empty());
    }

    #[test]
    fn crash_reports_accepts_local_case_insensitive() {
        for value in ["local", "LOCAL", " Local "] {
            let (base, cwd) =
                with_config("crash-reports-local", &format!(r#"{{"crash_reports": "{value}"}}"#));

            let config = resolve_with(default_overrides(), &base, &cwd);

            assert!(config.crash_reports, "'{value}' debe activar los informes locales");
            assert!(
                config.warnings.is_empty(),
                "un valor válido no debe avisar: {:?}",
                config.warnings
            );
        }
    }

    #[test]
    fn invalid_crash_reports_warns_and_stays_disabled() {
        let (base, cwd) = with_config("crash-reports-bad", r#"{"crash_reports": "remote"}"#);

        let config = resolve_with(default_overrides(), &base, &cwd);

        assert!(!config.crash_reports, "solo 'local' activa los informes");
        assert_eq!(config.warnings.len(), 1);
        assert!(config.warnings[0].contains("crash_reports"));
        assert!(config.warnings[0].contains("local"), "el aviso debe nombrar el valor válido");
    }

    #[test]
    fn telemetry_accepts_true_and_defaults_to_false() {
        let (base, cwd) = with_config("telemetry-on", r#"{"telemetry": true}"#);
        assert!(resolve_with(default_overrides(), &base, &cwd).telemetry);

        let (base, cwd) = with_config("telemetry-off", r#"{"telemetry": false}"#);
        assert!(!resolve_with(default_overrides(), &base, &cwd).telemetry);
    }

    #[test]
    fn shell_integration_accepts_only_auto() {
        for value in ["auto", "AUTO", " Auto "] {
            let (base, cwd) = with_config(
                "shell-integration-auto",
                &format!(r#"{{"shell_integration": "{value}"}}"#),
            );

            let config = resolve_with(default_overrides(), &base, &cwd);

            assert!(config.shell_integration, "'{value}' debe activar la integración");
            assert!(
                config.warnings.is_empty(),
                "un valor válido no debe avisar: {:?}",
                config.warnings
            );
        }
    }

    #[test]
    fn invalid_shell_integration_warns_and_stays_disabled() {
        for value in ["yes", "on", "true", "automatic"] {
            let (base, cwd) = with_config(
                "shell-integration-bad",
                &format!(r#"{{"shell_integration": "{value}"}}"#),
            );

            let config = resolve_with(default_overrides(), &base, &cwd);

            assert!(!config.shell_integration, "'{value}' no debe activar la integración");
            assert_eq!(config.warnings.len(), 1);
            assert!(config.warnings[0].contains("shell_integration"));
            assert!(config.warnings[0].contains("auto"));
        }
    }

    #[test]
    fn config_file_lives_in_the_environment_data_directory() {
        let env_dir = temp_root("env-config");
        std::fs::create_dir_all(&env_dir).unwrap();
        std::fs::write(env_dir.join(CONFIG_FILE_NAME), r#"{"history_retention_days": 7}"#).unwrap();
        let default_base = temp_root("env-config-default");
        let cwd = temp_root("env-config-cwd");

        let config = resolve_with(
            EnvOverrides { data_dir: Some(env_dir.to_str().unwrap()), ..EnvOverrides::default() },
            &default_base,
            &cwd,
        );

        assert_eq!(config.history_retention_days, 7);
        assert_eq!(config.source, Some(env_dir.join(CONFIG_FILE_NAME)));
    }
}

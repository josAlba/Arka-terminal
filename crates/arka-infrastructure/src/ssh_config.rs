//! Import of hosts declared in an OpenSSH client configuration.
//!
//! Supported directives: `Host` (multiple aliases per line), `HostName`,
//! `User`, `Port` and `IdentityFile`. Everything else is ignored: `Include`,
//! `ProxyJump`, `Match` blocks and unknown keywords. Only the auth *method* is
//! modelled; no key, agent or password material is ever read.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use arka_application::{ImportedHost, SshConfigError, SshConfigImporter};
use arka_domain::AuthMethod;

/// Reads `~/.ssh/config` (or an explicit file) into [`ImportedHost`] values.
#[derive(Debug, Default, Clone, Copy)]
pub struct FileSshConfigImporter;

impl FileSshConfigImporter {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    fn resolve_path(explicit: Option<&Path>) -> Result<PathBuf, SshConfigError> {
        if let Some(path) = explicit {
            return Ok(path.to_path_buf());
        }
        let home = home_dir().ok_or_else(|| {
            SshConfigError::new(
                "no se pudo determinar el directorio home (la variable HOME no está definida)",
            )
        })?;
        Ok(home.join(".ssh").join("config"))
    }
}

impl SshConfigImporter for FileSshConfigImporter {
    fn load(&self, path: Option<&Path>) -> Result<Vec<ImportedHost>, SshConfigError> {
        let path = Self::resolve_path(path)?;
        let contents = fs::read_to_string(&path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                SshConfigError::new(format!(
                    "no se encontró el archivo de configuración SSH: {}",
                    path.display()
                ))
            } else {
                SshConfigError::new(format!("no se pudo leer {}: {error}", path.display()))
            }
        })?;
        Ok(parse(&contents))
    }
}

/// One `Host` block while it is being read.
#[derive(Debug, Default)]
struct Block {
    aliases: Vec<String>,
    hostname: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    identity: Option<String>,
}

fn parse(contents: &str) -> Vec<ImportedHost> {
    let mut hosts = Vec::new();
    let mut block: Option<Block> = None;
    let default_user = default_user();

    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let mut parts = line.split_whitespace();
        let Some(keyword) = parts.next() else {
            continue;
        };
        let args: Vec<&str> = parts.collect();

        match keyword.to_ascii_lowercase().as_str() {
            "host" => {
                flush(&mut block, &mut hosts, &default_user);
                let aliases: Vec<String> = args
                    .iter()
                    .filter(|alias| !alias.contains('*') && !alias.contains('?'))
                    .map(|alias| (*alias).to_owned())
                    .collect();
                block = if aliases.is_empty() {
                    // A pure wildcard block (`Host *`) never becomes a host.
                    None
                } else {
                    Some(Block { aliases, ..Block::default() })
                };
            }
            // `Match` blocks have no portable representation here: skip every
            // directive until the next `Host` line.
            "match" => {
                flush(&mut block, &mut hosts, &default_user);
                block = None;
            }
            "hostname" => {
                if let (Some(block), Some(value)) = (block.as_mut(), args.first()) {
                    block.hostname = Some((*value).to_owned());
                }
            }
            "user" => {
                if let (Some(block), Some(value)) = (block.as_mut(), args.first()) {
                    block.user = Some((*value).to_owned());
                }
            }
            "port" => {
                // OpenSSH would reject `Port abc`; an import must not abort, so
                // a malformed or zero port falls back to the default 22.
                let parsed = args
                    .first()
                    .and_then(|value| value.parse::<u16>().ok())
                    .filter(|port| *port != 0);
                if let (Some(block), Some(port)) = (block.as_mut(), parsed) {
                    block.port = Some(port);
                }
            }
            "identityfile" => {
                if let (Some(block), Some(value)) = (block.as_mut(), args.first()) {
                    block.identity = Some(expand_home(value));
                }
            }
            _ => {}
        }
    }

    flush(&mut block, &mut hosts, &default_user);
    hosts
}

fn flush(block: &mut Option<Block>, hosts: &mut Vec<ImportedHost>, default_user: &str) {
    let Some(block) = block.take() else {
        return;
    };
    for alias in block.aliases {
        let hostname = block.hostname.clone().unwrap_or_else(|| alias.clone());
        let auth = match block.identity.as_deref() {
            Some(path) if !path.is_empty() => AuthMethod::PrivateKey { path: path.to_owned() },
            _ => AuthMethod::Agent,
        };
        hosts.push(ImportedHost {
            name: alias,
            hostname,
            port: block.port.unwrap_or(22),
            username: block.user.clone().unwrap_or_else(|| default_user.to_owned()),
            auth,
        });
    }
}

fn default_user() -> String {
    env::var("USER")
        .ok()
        .map(|user| user.trim().to_owned())
        .filter(|user| !user.is_empty())
        .unwrap_or_else(|| "root".to_owned())
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from).filter(|path| !path.as_os_str().is_empty())
}

fn expand_home(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(rest).display().to_string();
        }
    }
    path.to_owned()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempConfig(PathBuf);

    impl TempConfig {
        fn new(contents: &str) -> Self {
            let mut path = env::temp_dir();
            path.push(format!(
                "arka-ssh-config-{}-{}.conf",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::SeqCst)
            ));
            fs::write(&path, contents).expect("escribir configuración temporal");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempConfig {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn load(contents: &str) -> Vec<ImportedHost> {
        let file = TempConfig::new(contents);
        FileSshConfigImporter::new().load(Some(file.path())).expect("configuración válida")
    }

    fn key_path(host: &ImportedHost) -> Option<&str> {
        match &host.auth {
            AuthMethod::PrivateKey { path } => Some(path),
            AuthMethod::Agent | AuthMethod::Password => None,
        }
    }

    #[test]
    fn parses_a_basic_block_with_defaults() {
        let hosts = load(
            "\
Host prod
    HostName prod.example.com
    User deploy
",
        );

        assert_eq!(hosts.len(), 1);
        let host = &hosts[0];
        assert_eq!(host.name, "prod");
        assert_eq!(host.hostname, "prod.example.com");
        assert_eq!(host.port, 22);
        assert_eq!(host.username, "deploy");
        assert_eq!(host.auth, AuthMethod::Agent);
    }

    #[test]
    fn expands_multiple_aliases_into_separate_hosts() {
        let hosts = load(
            "\
Host web1 web2
    HostName web.example.com
    User deploy
    Port 2200
",
        );

        let names: Vec<&str> = hosts.iter().map(|host| host.name.as_str()).collect();
        assert_eq!(names, vec!["web1", "web2"]);
        assert!(hosts.iter().all(|host| host.hostname == "web.example.com"));
        assert!(hosts.iter().all(|host| host.port == 2200));
        assert!(hosts.iter().all(|host| host.username == "deploy"));
    }

    #[test]
    fn skips_wildcard_aliases_comments_and_unknown_directives() {
        let hosts = load(
            "\
# Comentario
Host *
    User ignorado
Host box-?
    Port 2222
Host prod
    HostName prod.example.com
    ProxyJump bastion
    Include ~/.ssh/otros
",
        );

        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].name, "prod");
        assert_eq!(hosts[0].hostname, "prod.example.com");
        assert_eq!(hosts[0].port, 22);
        assert_eq!(hosts[0].username, default_user());
    }

    #[test]
    fn reads_identity_file_user_and_port() {
        let hosts = load(
            "\
Host bastion
    HostName bastion.example.com
    User ops
    Port 2222
    IdentityFile ~/.ssh/id_ed25519
",
        );

        assert_eq!(hosts.len(), 1);
        let host = &hosts[0];
        assert_eq!(host.username, "ops");
        assert_eq!(host.port, 2222);
        assert_eq!(key_path(host), Some(expand_home("~/.ssh/id_ed25519").as_str()));
    }

    #[test]
    fn match_blocks_are_skipped_until_the_next_host() {
        let hosts = load(
            "\
Host first
    HostName first.example.com
    User deploy
Match host *.example.com
    User ignorado
Host second
    HostName second.example.com
",
        );

        let names: Vec<&str> = hosts.iter().map(|host| host.name.as_str()).collect();
        assert_eq!(names, vec!["first", "second"]);
        assert_eq!(hosts[0].username, "deploy");
        assert_eq!(hosts[1].username, default_user());
    }

    #[test]
    fn malformed_ports_fall_back_to_default() {
        let hosts = load(
            "\
Host abc
    Port abc
Host zero
    Port 0
Host big
    Port 70000
",
        );

        assert_eq!(hosts.len(), 3);
        assert!(hosts.iter().all(|host| host.port == 22));
    }

    #[test]
    fn missing_file_reports_a_clear_spanish_error() {
        let path =
            env::temp_dir().join(format!("arka-ssh-config-missing-{}.conf", std::process::id()));
        let _ = fs::remove_file(&path);

        let error =
            FileSshConfigImporter::new().load(Some(&path)).expect_err("el archivo no existe");

        assert!(error.0.contains("no se encontró"), "mensaje inesperado: {}", error.0);
        assert!(error.0.contains(&path.display().to_string()));
    }
}

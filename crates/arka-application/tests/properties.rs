//! Property tests for the application layer (ARK-903/ARK-904).
//!
//! Covers the invariants that keep logs safe (`SshConnectionKey` carries no
//! secret), the stability of user-facing error messages and the incremental
//! OSC 7 parser handling arbitrary chunks without panicking or losing its
//! bounded buffer.

use arka_application::{ApplicationError, Osc7Parser, SshAuthKind, SshConnectionKey};
use arka_domain::{HostId, SessionId};
use proptest::prelude::*;
use uuid::Uuid;

fn auth_kind() -> impl Strategy<Value = SshAuthKind> {
    prop::sample::select(vec![SshAuthKind::Password, SshAuthKind::PrivateKey, SshAuthKind::Agent])
}

fn key(
    host_id: u128,
    hostname: String,
    port: u16,
    username: String,
    auth_kind: SshAuthKind,
) -> SshConnectionKey {
    SshConnectionKey {
        host_id: HostId::from_uuid(Uuid::from_u128(host_id)),
        hostname,
        port,
        username,
        auth_kind,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn connection_key_debug_never_panics_on_arbitrary_text(
        hostname in any::<String>(),
        username in any::<String>(),
        port in any::<u16>(),
        host_id in any::<u128>(),
        auth in auth_kind(),
    ) {
        let debug = format!("{:?}", key(host_id, hostname, port, username, auth));
        prop_assert!(!debug.is_empty());
    }

    #[test]
    fn connection_key_debug_exposes_only_identity_fields(
        hostname in any::<String>(),
        username in any::<String>(),
        port in any::<u16>(),
        host_id in any::<u128>(),
        auth in auth_kind(),
    ) {
        let debug = format!("{:?}", key(host_id, hostname.clone(), port, username.clone(), auth));
        for field in ["host_id", "hostname", "port", "username", "auth_kind"] {
            prop_assert!(debug.contains(&format!("{field}:")), "falta {field}: {debug}");
        }
        // The key must be safe to log: it adds no credential-like field. The
        // migrated values are escaped by `Debug`, so arbitrary text stays inside
        // the quoted hostname/username and cannot inject a new field.
        for secret in ["password", "passphrase", "secret", "private_key", "key_path"] {
            let in_input = hostname.contains(secret) || username.contains(secret);
            prop_assert!(
                in_input || !debug.contains(secret),
                "Debug expone {secret}: {debug}"
            );
        }
    }

    #[test]
    fn invalid_input_error_keeps_the_payload(input in any::<String>()) {
        let message = ApplicationError::InvalidInput(input.clone()).to_string();
        prop_assert_eq!(message, format!("el comando o consulta no es válido: {input}"));
    }

    #[test]
    fn error_display_never_panics(
        name in any::<String>(),
        hostname in any::<String>(),
        username in any::<String>(),
        input in any::<String>(),
        port in any::<u16>(),
    ) {
        let duplicate = ApplicationError::DuplicateHost { name, hostname, port, username };
        let _ = duplicate.to_string();
        let _ = ApplicationError::HandlerNotRegistered(input.clone()).to_string();
        let _ = ApplicationError::InvalidInput(input).to_string();
    }

    #[test]
    fn osc7_parser_never_panics_on_arbitrary_chunks(
        chunks in prop::collection::vec(
            prop::collection::vec(any::<u8>(), 0..=256),
            0..=8,
        ),
    ) {
        let mut parser = Osc7Parser::new();
        for chunk in chunks {
            if let Some(update) = parser.feed(&chunk) {
                prop_assert!(!update.path.is_empty());
                prop_assert!(update.path.starts_with('/'), "ruta no absoluta: {:?}", update.path);
            }
        }
    }
}

#[test]
fn connection_key_debug_never_contains_a_password_sentinel() {
    let key = SshConnectionKey {
        host_id: HostId::from_uuid(Uuid::nil()),
        hostname: "srv.example.com".to_string(),
        port: 2222,
        username: "deploy".to_string(),
        auth_kind: SshAuthKind::Password,
    };

    let debug = format!("{key:?}");
    // Regression guard: the type models the auth *kind*, never the secret.
    assert!(!debug.contains("hunter2"), "Debug filtró una contraseña: {debug}");
    assert!(!debug.contains("P@ssw0rd"), "Debug filtró una contraseña: {debug}");
    assert!(!debug.contains("id_ed25519"), "Debug filtró una ruta de clave: {debug}");
}

#[test]
fn application_error_display_is_stable() {
    let host = HostId::from_uuid(Uuid::nil());
    let session = SessionId::from_uuid(Uuid::nil());

    assert_eq!(
        ApplicationError::PasswordRequired.to_string(),
        "se requiere una contraseña para guardar el host"
    );
    assert_eq!(
        ApplicationError::ProfileNotFound.to_string(),
        "no hay ningún perfil creado todavía"
    );
    assert_eq!(
        ApplicationError::HostNotFound(host).to_string(),
        format!("host no encontrado: {host}")
    );
    assert_eq!(
        ApplicationError::SessionAlreadyClosed(session).to_string(),
        format!("la sesión ya estaba cerrada: {session}")
    );
    assert_eq!(
        ApplicationError::DuplicateHost {
            name: "Producción".to_string(),
            hostname: "ssh.example.com".to_string(),
            port: 22,
            username: "deploy".to_string(),
        }
        .to_string(),
        "ya existe el host «Producción» para deploy@ssh.example.com:22; edítalo en lugar de crear uno nuevo"
    );
    assert_eq!(
        ApplicationError::InvalidInput("x".to_string()).to_string(),
        "el comando o consulta no es válido: x"
    );
}

#[test]
fn osc7_buffer_stays_bounded_under_noise() {
    let mut parser = Osc7Parser::new();
    for _ in 0..1_024 {
        assert!(parser.feed(&[b'n'; 1_024]).is_none());
    }
    // A valid sequence still wins after 1 MiB of unrelated output.
    let update = parser.feed(b"\x1b]7;file://host/repo\x07").expect("valid osc7 sequence");
    assert_eq!(update.host.as_deref(), Some("host"));
    assert_eq!(update.path, "/repo");
}

// NOTE: the quick-connect validation path does not exist yet in this crate (a
// separate change introduces it), so there is no command string to fuzz here.

//! Property tests for the pure value objects (ARK-904).
//!
//! Every parser must accept arbitrary input without panicking and every value
//! that parses must roundtrip through `Display` and its parser. Strategies use
//! small, fixed charsets so a counterexample is short and readable.

use arka_domain::{
    AccentColor, AuthMethod, DisplayName, Email, Host, HostError, HostId, Hostname, NewHost, Port,
    Tag, Username,
};
use chrono::{DateTime, Utc};
use proptest::prelude::*;

const LOWER: &[char] = &[
    'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's',
    't', 'u', 'v', 'w', 'x', 'y', 'z',
];
const ALNUM: &[char] = &[
    'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's',
    't', 'u', 'v', 'w', 'x', 'y', 'z', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L',
    'M', 'N', 'O', 'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', '0', '1', '2', '3', '4',
    '5', '6', '7', '8', '9',
];
const HOST: &[char] = &[
    'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's',
    't', 'u', 'v', 'w', 'x', 'y', 'z', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '.', '-',
    '_', ':', '[', ']',
];
const USER: &[char] = &[
    'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's',
    't', 'u', 'v', 'w', 'x', 'y', 'z', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '.', '_',
    '-',
];
const HEX: &[char] =
    &['0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f'];

fn text_from(chars: &'static [char], min: usize, max: usize) -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(chars.to_vec()), min..=max)
        .prop_map(|items| items.into_iter().collect())
}

fn valid_email() -> impl Strategy<Value = String> {
    let local = text_from(USER, 1, 20);
    let domain = text_from(USER, 1, 20);
    let tld = text_from(LOWER, 2, 10);
    (local, domain, tld).prop_map(|(local, domain, tld)| format!("{local}@{domain}.{tld}"))
}

fn valid_hex() -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(HEX.to_vec()), 6..=6)
        .prop_map(|items| items.into_iter().collect())
}

fn valid_auth() -> impl Strategy<Value = AuthMethod> {
    prop_oneof![
        Just(AuthMethod::Agent),
        Just(AuthMethod::Password),
        text_from(USER, 1, 40).prop_map(|path| AuthMethod::PrivateKey { path }),
    ]
}

fn valid_new_host() -> impl Strategy<Value = NewHost> {
    (
        text_from(ALNUM, 1, 64),
        text_from(HOST, 1, 200),
        prop::option::of(1u16..=u16::MAX),
        text_from(USER, 1, 64),
        valid_auth(),
        prop::collection::vec(text_from(USER, 1, 20), 0..=4),
        prop::option::of(text_from(ALNUM, 1, 30)),
    )
        .prop_map(|(name, hostname, port, username, auth, tags, group)| NewHost {
            name,
            hostname,
            port,
            username,
            auth,
            tags,
            group,
            jump_host_id: None,
            shell_enabled: true,
        })
}

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000, 0).expect("fixed timestamp")
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn arbitrary_input_never_panics(raw in any::<String>()) {
        let _ = Hostname::parse(raw.clone());
        let _ = DisplayName::parse(raw.clone());
        let _ = Username::parse(raw.clone());
        let _ = Tag::parse(raw.clone());
        let _ = Email::parse(raw.clone());
        let _ = AccentColor::parse_hex(&raw);
        let _ = raw.parse::<HostId>();
    }

    #[test]
    fn host_create_never_panics(
        raw in any::<String>(),
        port in any::<u16>(),
        tags in prop::collection::vec(any::<String>(), 0..=4),
        group in prop::option::of(any::<String>()),
    ) {
        let new = NewHost {
            name: raw.clone(),
            hostname: raw.clone(),
            port: Some(port),
            username: raw,
            auth: AuthMethod::Agent,
            tags,
            group,
            jump_host_id: None,
            shell_enabled: true,
        };
        let _ = Host::create(HostId::new(), new, now());
    }

    #[test]
    fn hostname_roundtrips_through_display(raw in text_from(HOST, 1, 128)) {
        let parsed = Hostname::parse(raw).expect("generated hostname is valid");
        prop_assert_eq!(parsed.to_string(), parsed.as_str());
        prop_assert_eq!(Hostname::parse(parsed.as_str()), Ok(parsed.clone()));
    }

    #[test]
    fn display_name_roundtrips_through_display(raw in text_from(ALNUM, 1, 64)) {
        let parsed = DisplayName::parse(raw).expect("generated name is valid");
        prop_assert_eq!(parsed.to_string(), parsed.as_str());
        prop_assert_eq!(DisplayName::parse(parsed.as_str()), Ok(parsed.clone()));
    }

    #[test]
    fn username_roundtrips_through_display(raw in text_from(USER, 1, 64)) {
        let parsed = Username::parse(raw).expect("generated username is valid");
        prop_assert_eq!(parsed.to_string(), parsed.as_str());
        prop_assert_eq!(Username::parse(parsed.as_str()), Ok(parsed.clone()));
    }

    #[test]
    fn port_respects_the_non_zero_invariant(value in any::<u16>()) {
        match Port::new(value) {
            Ok(port) => {
                prop_assert_ne!(value, 0);
                prop_assert_eq!(port.value(), value);
                prop_assert_eq!(port.to_string(), value.to_string());
            }
            Err(error) => {
                prop_assert_eq!(error, HostError::InvalidPort);
                prop_assert_eq!(value, 0);
            }
        }
    }

    #[test]
    fn valid_email_roundtrips_through_display(raw in valid_email()) {
        let parsed = Email::parse(raw).expect("generated email is valid");
        prop_assert_eq!(parsed.to_string(), parsed.as_str());
        prop_assert_eq!(Email::parse(parsed.as_str()), Ok(parsed.clone()));
        prop_assert_eq!(parsed.as_str().matches('@').count(), 1);
        prop_assert!(parsed
            .as_str()
            .split_once('@')
            .is_some_and(|(local, domain)| !local.is_empty() && domain.contains('.')));
    }

    #[test]
    fn accent_color_roundtrips_through_hex(raw in valid_hex()) {
        let color = AccentColor::parse_hex(&raw).expect("generated hex is valid");
        prop_assert_eq!(color.to_hex(), format!("#{raw}"));
        prop_assert_eq!(color.to_string(), format!("#{raw}"));
        prop_assert_eq!(AccentColor::parse_hex(&color.to_hex()), Ok(color));
        prop_assert_eq!(AccentColor::parse_hex(&format!("#{raw}")), Ok(color));
    }

    #[test]
    fn duplicate_preserves_connection_data(
        new in valid_new_host(),
        new_name in text_from(ALNUM, 1, 64),
        new_id in any::<u128>(),
        seconds in 0i64..=4_000_000_000,
    ) {
        let host = Host::create(HostId::new(), new, now()).expect("generated host is valid");
        let at = DateTime::from_timestamp(seconds, 0).expect("generated timestamp is valid");
        let copy_id = HostId::from_uuid(uuid::Uuid::from_u128(new_id));

        let copy = host.duplicate(copy_id, new_name, at).expect("generated name is valid");

        prop_assert_eq!(copy.id(), copy_id);
        prop_assert_ne!(copy.id(), host.id());
        prop_assert_eq!(copy.endpoint(), host.endpoint());
        prop_assert_eq!(copy.hostname(), host.hostname());
        prop_assert_eq!(copy.port(), host.port());
        prop_assert_eq!(copy.username(), host.username());
        prop_assert_eq!(copy.auth(), host.auth());
        prop_assert_eq!(copy.group(), host.group());
        prop_assert_eq!(copy.tags().collect::<Vec<_>>(), host.tags().collect::<Vec<_>>());
        prop_assert_eq!(copy.is_favorite(), host.is_favorite());
        prop_assert_eq!(copy.created_at(), at);
        prop_assert_eq!(copy.updated_at(), at);
    }
}

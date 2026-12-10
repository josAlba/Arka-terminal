//! Remote git context over the shared SSH transport (ARK-601).
//!
//! The inspector opens one `exec` channel per call on the transport owned by
//! [`SshConnectionManager`] (ADR 0007), so inspecting a remote working copy
//! does not repeat a handshake nor authentication. The remote script mirrors
//! the local `GitCliInspector`: it shells out to `git -C <path>` with the path
//! always single-quoted, and prints nothing when the directory is not a repo.

use std::{
    sync::{mpsc::Receiver, Arc},
    time::{Duration, Instant},
};

use arka_application::{
    RemoteWorkspaceInspector, SshAuthKind, SshChannelEvent, SshChannelRequest, SshConnectionKey,
    SshConnectionManager, WorkspaceError,
};
use arka_domain::{AuthMethod, GitContext, Host, WorkspaceContext};

/// Upper bound for one remote inspection. `git` is quick on small repos, so
/// this only trips on a hung transport.
const EXEC_TIMEOUT: Duration = Duration::from_secs(10);

/// Detects the git context of a remote directory over the shared SSH manager.
pub struct SshRemoteGitInspector {
    manager: Arc<dyn SshConnectionManager>,
}

impl SshRemoteGitInspector {
    #[must_use]
    pub fn new(manager: Arc<dyn SshConnectionManager>) -> Self {
        Self { manager }
    }
}

impl RemoteWorkspaceInspector for SshRemoteGitInspector {
    fn inspect(&self, host: &Host, path: &str) -> Result<WorkspaceContext, WorkspaceError> {
        let key = connection_key(host);
        let request = SshChannelRequest::Exec { command: build_script(path) };
        let (channel, events) = self.manager.open_channel(&key, request).map_err(|error| {
            WorkspaceError::new(format!("no se pudo abrir el canal SSH para git: {error}"))
        })?;

        let collected = collect_exec_stdout(events, EXEC_TIMEOUT);
        // Best-effort: the transport and its other channels stay alive.
        let _ = self.manager.close_channel(channel);

        parse_remote_workspace(path, &collected?)
    }
}

/// Builds the transport identity for `host`. Carries no secret: only the auth
/// *kind* (ADR 0007).
fn connection_key(host: &Host) -> SshConnectionKey {
    let auth_kind = match host.auth() {
        AuthMethod::Password => SshAuthKind::Password,
        AuthMethod::PrivateKey { .. } => SshAuthKind::PrivateKey,
        AuthMethod::Agent => SshAuthKind::Agent,
    };
    SshConnectionKey {
        host_id: host.id(),
        hostname: host.hostname().to_string(),
        port: host.port(),
        username: host.username().to_string(),
        auth_kind,
    }
}

/// Quotes `value` as one POSIX shell word.
///
/// Everything is wrapped in single quotes, so spaces, `$`, backticks and `;`
/// are literal. An embedded apostrophe closes the quote, emits an escaped one
/// and reopens it (`'` -> `'\''`).
fn shell_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for character in value.chars() {
        if character == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(character);
        }
    }
    quoted.push('\'');
    quoted
}

/// One-shot remote script: emits `ARKA_*` keys for a repo and nothing for a
/// plain directory (exit 0 either way).
///
/// `ARKA_UPSTREAM` is only emitted when the branch tracks something, and the
/// divergence range is only queried in that case (ARK-608).
fn build_script(path: &str) -> String {
    let path = shell_quote(path);
    format!(
        r#"root=$(git -C {path} rev-parse --show-toplevel 2>/dev/null) || exit 0
[ -n "$root" ] || exit 0
branch=$(git -C {path} rev-parse --abbrev-ref HEAD 2>/dev/null)
short_head=$(git -C {path} rev-parse --short HEAD 2>/dev/null)
dirty=$(git -C {path} status --porcelain 2>/dev/null | head -n 1)
upstream=$(git -C {path} rev-parse --abbrev-ref --symbolic-full-name '@{{upstream}}' 2>/dev/null)
counts=
[ -z "$upstream" ] || counts=$(git -C {path} rev-list --left-right --count "HEAD...@{{upstream}}" 2>/dev/null)
printf 'ARKA_ROOT=%s\n' "$root"
printf 'ARKA_BRANCH=%s\n' "$branch"
[ -z "$short_head" ] || printf 'ARKA_HEAD=%s\n' "$short_head"
if [ -n "$dirty" ]; then printf 'ARKA_DIRTY=1\n'; else printf 'ARKA_DIRTY=0\n'; fi
[ -z "$upstream" ] || printf 'ARKA_UPSTREAM=%s\n' "$upstream"
[ -z "$counts" ] || printf 'ARKA_COUNTS=%s\n' "$counts"
"#
    )
}

/// Collects an exec channel's stdout until it ends, bounded by `timeout`.
///
/// `ExitStatus(0)` and `Eof` are success; a non-zero exit or a channel error is
/// reported with a clear message. Data is concatenated in arrival order.
fn collect_exec_stdout(
    events: Receiver<SshChannelEvent>,
    timeout: Duration,
) -> Result<Vec<u8>, WorkspaceError> {
    let deadline = Instant::now() + timeout;
    let mut stdout = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(timeout_error(timeout));
        }

        match events.recv_timeout(remaining) {
            Ok(SshChannelEvent::Connected) => {}
            Ok(SshChannelEvent::Data(chunk)) => stdout.extend_from_slice(&chunk),
            Ok(SshChannelEvent::ExitStatus(0)) => return Ok(stdout),
            Ok(SshChannelEvent::ExitStatus(code)) => {
                return Err(WorkspaceError::new(format!(
                    "el comando git remoto falló (código {code})"
                )));
            }
            Ok(SshChannelEvent::Eof) => return Ok(stdout),
            Ok(SshChannelEvent::Error(message)) => {
                return Err(WorkspaceError::new(format!("el canal SSH de git falló: {message}")));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return Err(timeout_error(timeout)),
            // The producer went away without an explicit end of stream: treat
            // whatever arrived as the whole payload.
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(stdout),
        }
    }
}

fn timeout_error(timeout: Duration) -> WorkspaceError {
    WorkspaceError::new(format!(
        "la inspección remota de git superó el tiempo límite de {} s",
        timeout.as_secs()
    ))
}

/// Parses the `ARKA_*` payload into a [`WorkspaceContext`].
///
/// Empty output means "not a repo" (the script exits 0 without printing).
/// Non-empty output without `ARKA_ROOT` is malformed and reported as an error.
fn parse_remote_workspace(path: &str, raw: &[u8]) -> Result<WorkspaceContext, WorkspaceError> {
    let text = String::from_utf8_lossy(raw);
    if text.trim().is_empty() {
        return Ok(WorkspaceContext::new(path, None));
    }

    let mut root = None;
    let mut branch = None;
    let mut head = None;
    let mut dirty = None;
    let mut upstream = None;
    let mut ahead = 0;
    let mut behind = 0;

    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "ARKA_ROOT" => root = Some(value.to_owned()),
            "ARKA_BRANCH" => branch = Some(value.to_owned()),
            "ARKA_HEAD" => {
                if !value.is_empty() {
                    head = Some(value.to_owned());
                }
            }
            "ARKA_UPSTREAM" => {
                if !value.is_empty() {
                    upstream = Some(value.to_owned());
                }
            }
            "ARKA_DIRTY" => {
                dirty = Some(match value {
                    "1" => true,
                    "0" => false,
                    other => {
                        return Err(WorkspaceError::new(format!(
                            "valor ARKA_DIRTY inválido: {other}"
                        )));
                    }
                });
            }
            "ARKA_COUNTS" => {
                let mut parts = value.split_whitespace();
                let parsed_ahead = parts.next().and_then(|part| part.parse::<usize>().ok());
                let parsed_behind = parts.next().and_then(|part| part.parse::<usize>().ok());
                let (Some(parsed_ahead), Some(parsed_behind)) = (parsed_ahead, parsed_behind)
                else {
                    return Err(WorkspaceError::new(format!(
                        "valor ARKA_COUNTS inválido: {value}"
                    )));
                };
                ahead = parsed_ahead;
                behind = parsed_behind;
            }
            _ => {}
        }
    }

    let root = root
        .filter(|root| !root.is_empty())
        .ok_or_else(|| WorkspaceError::new("la salida remota de git no incluye ARKA_ROOT"))?;
    let branch = branch.filter(|branch| !branch.is_empty()).unwrap_or_else(|| "HEAD".to_owned());
    let dirty = dirty.unwrap_or(false);

    Ok(WorkspaceContext::new(
        path,
        Some(GitContext::new(root, branch, head, dirty, ahead, behind).with_upstream(upstream)),
    ))
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{mpsc, Mutex},
    };

    use arka_application::{SshChannelId, SshManagerError, SshTransportState};
    use arka_domain::{HostId, NewHost};
    use chrono::Utc;

    use super::*;

    fn test_host(auth: AuthMethod) -> Host {
        Host::create(
            HostId::new(),
            NewHost {
                name: "Servidor de pruebas".to_string(),
                hostname: "srv.example.com".to_string(),
                port: Some(2222),
                username: "deploy".to_string(),
                auth,
                tags: vec![],
                group: None,
                jump_host_id: None,
                shell_enabled: true,
            },
            Utc::now(),
        )
        .expect("valid host fixture")
    }

    fn collect_from(
        events: Vec<SshChannelEvent>,
        timeout: Duration,
    ) -> Result<Vec<u8>, WorkspaceError> {
        let (tx, rx) = mpsc::channel();
        for event in events {
            tx.send(event).expect("receptor vivo");
        }
        drop(tx);
        collect_exec_stdout(rx, timeout)
    }

    #[test]
    fn shell_quote_wraps_plain_words() {
        assert_eq!(shell_quote("simple"), "'simple'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("/srv/my repo"), "'/srv/my repo'");
    }

    #[test]
    fn shell_quote_escapes_apostrophes() {
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote("a'b'c"), "'a'\\''b'\\''c'");
    }

    #[test]
    fn script_quotes_the_path_in_every_git_invocation() {
        let script = build_script("/srv/my repo's app");
        let quoted = "'/srv/my repo'\\''s app'";
        for expected in [
            format!("git -C {quoted} rev-parse --show-toplevel"),
            format!("git -C {quoted} rev-parse --abbrev-ref HEAD"),
            format!("git -C {quoted} rev-parse --short HEAD"),
            format!("git -C {quoted} status --porcelain"),
            format!("git -C {quoted} rev-parse --abbrev-ref --symbolic-full-name"),
            format!("git -C {quoted} rev-list --left-right --count"),
        ] {
            assert!(script.contains(&expected), "falta en el script: {expected}");
        }
        assert!(!script.contains("git -C /srv"), "el path no debe ir sin comillas");
    }

    #[test]
    fn script_queries_divergence_only_when_an_upstream_exists() {
        let script = build_script("/srv/app");
        assert!(script.contains("ARKA_UPSTREAM"), "el script debe emitir el upstream");
        assert!(
            script.contains("[ -z \"$upstream\" ] || counts="),
            "rev-list debe quedar condicionado al upstream"
        );
    }

    #[test]
    fn empty_output_means_not_a_repo() {
        let workspace = parse_remote_workspace("/srv/app", b"").expect("sin repo no es error");
        assert_eq!(workspace.path(), "/srv/app");
        assert!(!workspace.is_repo());
        assert_eq!(workspace.git(), None);

        // Whitespace only behaves like empty output.
        let workspace = parse_remote_workspace("/srv/app", b"\n").expect("sin repo no es error");
        assert!(!workspace.is_repo());
    }

    #[test]
    fn parses_a_clean_repo_with_an_upstream() {
        let payload = b"ARKA_ROOT=/srv/app\nARKA_BRANCH=main\nARKA_HEAD=abc1234\nARKA_DIRTY=0\nARKA_UPSTREAM=origin/main\n";
        let workspace = parse_remote_workspace("/srv/app/sub", payload).expect("repo válido");

        assert_eq!(workspace.path(), "/srv/app/sub");
        let git = workspace.git().expect("repo detectado");
        assert_eq!(git.root(), "/srv/app");
        assert_eq!(git.branch(), "main");
        assert_eq!(git.head(), Some("abc1234"));
        assert!(!git.is_dirty());
        assert_eq!((git.ahead(), git.behind()), (0, 0));
        assert_eq!(git.upstream(), Some("origin/main"));
        assert!(git.has_upstream());
        assert_eq!(git.summary(), "main");
    }

    #[test]
    fn a_remote_branch_without_upstream_says_so() {
        let payload = b"ARKA_ROOT=/srv/app\nARKA_BRANCH=main\nARKA_DIRTY=0\n";
        let workspace = parse_remote_workspace("/srv/app", payload).expect("repo válido");

        let git = workspace.git().expect("repo detectado");
        assert!(!git.has_upstream());
        assert_eq!(git.upstream(), None);
        assert_eq!((git.ahead(), git.behind()), (0, 0));
        assert!(git.summary().contains("sin upstream"), "resumen: {}", git.summary());
    }

    #[test]
    fn parses_dirty_state_and_ahead_behind_counts() {
        let payload = b"ARKA_ROOT=/srv/app\nARKA_BRANCH=feat/x\nARKA_HEAD=abc1234\nARKA_DIRTY=1\nARKA_UPSTREAM=origin/feat/x\nARKA_COUNTS=2\t3\n";
        let workspace = parse_remote_workspace("/srv/app", payload).expect("repo válido");

        let git = workspace.git().expect("repo detectado");
        assert!(git.is_dirty());
        assert_eq!((git.ahead(), git.behind()), (2, 3));
        assert_eq!(git.upstream(), Some("origin/feat/x"));
        assert_eq!(git.summary(), "feat/x* ↑2 ↓3");
    }

    #[test]
    fn detached_head_falls_back_to_head_branch() {
        let payload = b"ARKA_ROOT=/srv/app\nARKA_BRANCH=\nARKA_DIRTY=0\n";
        let workspace = parse_remote_workspace("/srv/app", payload).expect("repo válido");
        assert_eq!(workspace.git().expect("repo detectado").branch(), "HEAD");
    }

    #[test]
    fn non_empty_output_without_root_is_malformed() {
        let error = parse_remote_workspace("/srv/app", b"ARKA_BRANCH=main\n")
            .expect_err("sin ARKA_ROOT la salida es inválida");
        assert!(error.0.contains("ARKA_ROOT"), "mensaje inesperado: {}", error.0);
    }

    #[test]
    fn rejects_an_invalid_dirty_flag() {
        let payload = b"ARKA_ROOT=/srv/app\nARKA_BRANCH=main\nARKA_DIRTY=maybe\n";
        let error = parse_remote_workspace("/srv/app", payload)
            .expect_err("un flag dirty desconocido es inválido");
        assert!(error.0.contains("ARKA_DIRTY"), "mensaje inesperado: {}", error.0);
    }

    #[test]
    fn rejects_invalid_ahead_behind_counts() {
        let payload = b"ARKA_ROOT=/srv/app\nARKA_BRANCH=main\nARKA_COUNTS=2\n";
        let error = parse_remote_workspace("/srv/app", payload)
            .expect_err("los contadores deben ser dos enteros");
        assert!(error.0.contains("ARKA_COUNTS"), "mensaje inesperado: {}", error.0);
    }

    #[test]
    fn collect_exec_stdout_concatenates_data_until_a_zero_exit_status() {
        let stdout = collect_from(
            vec![
                SshChannelEvent::Connected,
                SshChannelEvent::Data(b"ARKA_ROOT=/srv/app\n".to_vec()),
                SshChannelEvent::Data(b"ARKA_DIRTY=0\n".to_vec()),
                SshChannelEvent::ExitStatus(0),
            ],
            Duration::from_secs(5),
        )
        .expect("salida completa");

        assert_eq!(stdout, b"ARKA_ROOT=/srv/app\nARKA_DIRTY=0\n");
    }

    #[test]
    fn collect_exec_stdout_accepts_eof_as_end_of_stream() {
        let stdout = collect_from(
            vec![SshChannelEvent::Data(b"ARKA_ROOT=/srv/app\n".to_vec()), SshChannelEvent::Eof],
            Duration::from_secs(5),
        )
        .expect("eof cierra el canal sin estado de salida");

        assert_eq!(stdout, b"ARKA_ROOT=/srv/app\n");
    }

    #[test]
    fn collect_exec_stdout_rejects_a_non_zero_exit_status() {
        let error = collect_from(vec![SshChannelEvent::ExitStatus(2)], Duration::from_secs(5))
            .expect_err("un código distinto de cero es un error");
        assert!(error.0.contains("código 2"), "mensaje inesperado: {}", error.0);
    }

    #[test]
    fn collect_exec_stdout_reports_channel_errors() {
        let error = collect_from(
            vec![SshChannelEvent::Error("canal caído".to_string())],
            Duration::from_secs(5),
        )
        .expect_err("el error de canal se propaga");
        assert!(error.0.contains("canal caído"), "mensaje inesperado: {}", error.0);
    }

    #[test]
    fn collect_exec_stdout_times_out_without_events() {
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        let error = collect_exec_stdout(rx, Duration::from_millis(50))
            .expect_err("sin eventos debe agotar el tiempo límite");
        drop(tx);

        assert!(error.0.contains("tiempo límite"), "mensaje inesperado: {}", error.0);
        assert!(started.elapsed() < Duration::from_secs(2), "el timeout no fue acotado");
    }

    /// Local double of the manager port: records requests and serves canned
    /// channel events. No SSH I/O involved.
    #[derive(Default)]
    struct FakeSshConnectionManager {
        state: Mutex<FakeState>,
    }

    #[derive(Default)]
    struct FakeState {
        next_channel: u64,
        requests: Vec<(SshConnectionKey, SshChannelRequest)>,
        channels: HashMap<SshChannelId, mpsc::Sender<SshChannelEvent>>,
        closed: Vec<SshChannelId>,
        events: Vec<SshChannelEvent>,
        failure: Option<SshManagerError>,
    }

    impl FakeSshConnectionManager {
        fn serving(events: Vec<SshChannelEvent>) -> Self {
            let fake = Self::default();
            fake.state.lock().expect("estado del fake").events = events;
            fake
        }

        fn failing(error: SshManagerError) -> Self {
            let fake = Self::default();
            fake.state.lock().expect("estado del fake").failure = Some(error);
            fake
        }

        fn requests(&self) -> Vec<(SshConnectionKey, SshChannelRequest)> {
            self.state.lock().expect("estado del fake").requests.clone()
        }

        fn closed(&self) -> Vec<SshChannelId> {
            self.state.lock().expect("estado del fake").closed.clone()
        }
    }

    impl SshConnectionManager for FakeSshConnectionManager {
        fn open_channel(
            &self,
            key: &SshConnectionKey,
            request: SshChannelRequest,
        ) -> Result<(SshChannelId, Receiver<SshChannelEvent>), SshManagerError> {
            let mut state = self.state.lock().expect("estado del fake");
            state.requests.push((key.clone(), request));
            if let Some(failure) = state.failure.clone() {
                return Err(failure);
            }

            state.next_channel += 1;
            let id = SshChannelId::new(state.next_channel);
            let (tx, rx) = mpsc::channel();
            for event in std::mem::take(&mut state.events) {
                tx.send(event).expect("receptor recién creado");
            }
            state.channels.insert(id, tx);
            Ok((id, rx))
        }

        fn write(&self, _channel: SshChannelId, _data: &[u8]) -> Result<(), SshManagerError> {
            Ok(())
        }

        fn resize(
            &self,
            _channel: SshChannelId,
            _cols: u16,
            _rows: u16,
        ) -> Result<(), SshManagerError> {
            Ok(())
        }

        fn close_channel(&self, channel: SshChannelId) -> Result<(), SshManagerError> {
            let mut state = self.state.lock().expect("estado del fake");
            state.channels.remove(&channel);
            state.closed.push(channel);
            Ok(())
        }

        fn transport_state(&self, _key: &SshConnectionKey) -> Option<SshTransportState> {
            None
        }

        fn subscribe_transport(&self) -> Receiver<(SshConnectionKey, SshTransportState)> {
            let (_tx, rx) = mpsc::channel();
            rx
        }
    }

    #[test]
    fn inspect_opens_one_exec_channel_for_the_host_and_closes_it() {
        let host = test_host(AuthMethod::Password);
        let payload = b"ARKA_ROOT=/srv/app\nARKA_BRANCH=main\nARKA_HEAD=abc1234\nARKA_DIRTY=0\n";
        let manager = Arc::new(FakeSshConnectionManager::serving(vec![
            SshChannelEvent::Connected,
            SshChannelEvent::Data(payload.to_vec()),
            SshChannelEvent::ExitStatus(0),
        ]));
        let inspector = SshRemoteGitInspector::new(manager.clone());

        let workspace = inspector.inspect(&host, "/srv/app").expect("contexto remoto");

        assert_eq!(workspace.git().expect("repo detectado").branch(), "main");

        let requests = manager.requests();
        assert_eq!(requests.len(), 1, "un solo canal exec por inspección");
        let (key, request) = &requests[0];
        assert_eq!(key.host_id, host.id());
        assert_eq!(key.hostname, "srv.example.com");
        assert_eq!(key.port, 2222);
        assert_eq!(key.username, "deploy");
        assert_eq!(key.auth_kind, SshAuthKind::Password);
        assert_eq!(request, &SshChannelRequest::Exec { command: build_script("/srv/app") });
        assert_eq!(manager.closed().len(), 1, "el canal se cierra tras la inspección");
    }

    #[test]
    fn inspect_reports_a_plain_directory_as_not_a_repo() {
        let host = test_host(AuthMethod::Agent);
        let manager = Arc::new(FakeSshConnectionManager::serving(vec![
            SshChannelEvent::Connected,
            SshChannelEvent::ExitStatus(0),
        ]));
        let inspector = SshRemoteGitInspector::new(manager);

        let workspace = inspector.inspect(&host, "/srv/plain").expect("sin repo no es error");

        assert!(!workspace.is_repo());
        assert_eq!(workspace.path(), "/srv/plain");
    }

    #[test]
    fn inspect_surfaces_channel_open_failures() {
        let host =
            test_host(AuthMethod::PrivateKey { path: "/home/deploy/.ssh/id_ed25519".into() });
        let manager = Arc::new(FakeSshConnectionManager::failing(SshManagerError::Unavailable));
        let inspector = SshRemoteGitInspector::new(manager);

        let error = inspector.inspect(&host, "/srv/app").expect_err("sin gestor no hay datos");
        assert!(!error.0.is_empty());
    }

    #[test]
    fn inspect_surfaces_a_non_zero_exit_status() {
        let host = test_host(AuthMethod::Password);
        let manager = Arc::new(FakeSshConnectionManager::serving(vec![
            SshChannelEvent::Connected,
            SshChannelEvent::ExitStatus(3),
        ]));
        let inspector = SshRemoteGitInspector::new(manager);

        let error = inspector.inspect(&host, "/srv/app").expect_err("el fallo remoto se propaga");
        assert!(error.0.contains("código 3"), "mensaje inesperado: {}", error.0);
    }
}

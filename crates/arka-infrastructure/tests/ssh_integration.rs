//! End-to-end SSH integration against an embedded `russh` server.
//!
//! These tests exercise the real transport (TCP, key exchange, password auth,
//! session channels) of [`RusshConnectionManager`], which the unit tests only
//! cover with fakes. The server accepts user `arka` / password `secret`.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    net::{SocketAddr, TcpListener as StdListener},
    sync::{Arc, Mutex, Once},
    time::Duration,
};

use arka_application::{
    FileTransfer, HostRepository, RepositoryError, SecretError, SecretStore, SshChannelEvent,
    SshChannelRequest, SshConnectionKey, SshConnectionManager,
};
use arka_domain::{AuthMethod, Host, HostId, NewHost};
use arka_infrastructure::{
    auth_prompt_channel_with_timeout, AuthPromptHandle, AuthPrompter, RepositoryAuthResolver,
    RusshConnectionManager, RusshSftpTransfer,
};
use chrono::Utc;
use russh::{
    keys::PrivateKey,
    server::{Auth, ChannelOpenHandle, Msg, Response, Server as _, Session},
    Channel, ChannelId,
};
use tokio::net::TcpListener;
use zeroize::Zeroizing;

const USER: &str = "arka";
const PASSWORD: &str = "secret";
const OTP: &str = "654321";
const EXEC_MARKER: &str = "ARKA_EXEC_OK";

struct MemoryHosts(Mutex<HashMap<HostId, Host>>);
struct MemorySecrets(Mutex<HashMap<HostId, String>>);

impl HostRepository for MemoryHosts {
    fn save(&self, host: &Host) -> Result<(), RepositoryError> {
        self.0.lock().unwrap().insert(host.id(), host.clone());
        Ok(())
    }

    fn find_by_id(&self, id: HostId) -> Result<Option<Host>, RepositoryError> {
        Ok(self.0.lock().unwrap().get(&id).cloned())
    }

    fn list(&self) -> Result<Vec<Host>, RepositoryError> {
        Ok(self.0.lock().unwrap().values().cloned().collect())
    }

    fn delete(&self, id: HostId) -> Result<(), RepositoryError> {
        self.0.lock().unwrap().remove(&id);
        Ok(())
    }
}

impl SecretStore for MemorySecrets {
    fn set_password(&self, host: HostId, password: &str) -> Result<(), SecretError> {
        self.0.lock().unwrap().insert(host, password.to_owned());
        Ok(())
    }

    fn get_password(&self, host: HostId) -> Result<Option<String>, SecretError> {
        Ok(self.0.lock().unwrap().get(&host).cloned())
    }

    fn delete_password(&self, host: HostId) -> Result<(), SecretError> {
        self.0.lock().unwrap().remove(&host);
        Ok(())
    }
}

#[derive(Clone)]
struct TestServer;

impl russh::server::Server for TestServer {
    type Handler = TestHandler;

    fn new_client(&mut self, _peer: Option<SocketAddr>) -> Self::Handler {
        TestHandler::default()
    }
}

#[derive(Clone, Default)]
struct TestHandler {
    direct_tcpip: Arc<Mutex<HashSet<ChannelId>>>,
}

impl russh::server::Handler for TestHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if user == USER && password == PASSWORD {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        user: &str,
        _submethods: &str,
        response: Option<Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        let Some(mut responses) = response else {
            // First round: ask for the one-time password.
            return Ok(Auth::Partial {
                name: Cow::Borrowed("OTP"),
                instructions: Cow::Borrowed("Introduce el código"),
                prompts: Cow::Owned(vec![(Cow::Borrowed("Código:"), false)]),
            });
        };
        let answer = responses.next().unwrap_or_default();
        if user == USER && &answer[..] == OTP.as_bytes() {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _cols: u32,
        _rows: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        // Accept before dialing upstream: some clients start sending as soon
        // as the open confirmation arrives.
        if let Ok(mut channels) = self.direct_tcpip.lock() {
            channels.insert(channel.id());
        }
        reply.accept().await;
        let target = format!("{host_to_connect}:{port_to_connect}");
        let mut upstream = match tokio::net::TcpStream::connect(&target).await {
            Ok(stream) => stream,
            Err(_) => return Ok(()),
        };
        tokio::spawn(async move {
            let mut downstream = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut downstream, &mut upstream).await;
        });
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        _name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        // The embedded server intentionally refuses every subsystem, so the
        // SFTP adapter must surface a clear error instead of hanging.
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        session.data(channel, b"arka-shell ready\r\n".to_vec())?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        _data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        session.data(channel, format!("{EXEC_MARKER}\n").into_bytes())?;
        session.exit_status_request(channel, 0)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.direct_tcpip.lock().is_ok_and(|channels| channels.contains(&channel)) {
            // Tunneled bytes belong to the proxied connection, never to the
            // shell echo used by the other tests.
            return Ok(());
        }
        if data == b"exit\n" {
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            session.close(channel)?;
        } else {
            let reply = format!("echo:{}\r\n", String::from_utf8_lossy(data));
            session.data(channel, reply.into_bytes())?;
        }
        Ok(())
    }
}

struct ServerGuard {
    addr: SocketAddr,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        // The server task is bound to the process; dropping the guard is enough
        // for the test process. No fixed sleeps are used to synchronize.
        let _ = self.addr;
    }
}

fn host_key_policy_insecure() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Integration test only: do not touch the real ~/.ssh/known_hosts.
        std::env::set_var("ARKA_SSH_HOST_KEY_POLICY", "insecure");
    });
}

fn start_server() -> ServerGuard {
    // Bind synchronously so the address is known before the server task starts.
    let std_listener = StdListener::bind(("127.0.0.1", 0)).expect("bind test server");
    std_listener.set_nonblocking(true).expect("nonblocking listener");
    let addr = std_listener.local_addr().expect("local addr");

    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("server runtime");
        runtime.block_on(async move {
            let listener = TcpListener::from_std(std_listener).expect("tokio listener");
            let config = Arc::new(russh::server::Config {
                inactivity_timeout: Some(Duration::from_secs(30)),
                auth_rejection_time: Duration::from_millis(10),
                auth_rejection_time_initial: Some(Duration::from_millis(0)),
                keys: vec![PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519)
                    .expect("server host key")],
                ..Default::default()
            });
            let mut server = TestServer;
            let _ = server.run_on_socket(config, &listener).await;
        });
    });

    ServerGuard { addr }
}

struct Fixture {
    manager: Arc<RusshConnectionManager>,
    key: SshConnectionKey,
    host: Host,
}

fn fixture(addr: SocketAddr) -> Fixture {
    fixture_with_password(addr, PASSWORD)
}

fn fixture_with_password(addr: SocketAddr, password: &str) -> Fixture {
    fixture_built(addr, password, |resolver| {
        RusshConnectionManager::new(resolver).expect("manager")
    })
}

/// Fixture whose manager answers keyboard-interactive challenges through
/// `prompter` (ARK-225).
fn fixture_with_auth_prompter(
    addr: SocketAddr,
    password: &str,
    prompter: Arc<dyn AuthPrompter>,
) -> Fixture {
    fixture_built(addr, password, move |resolver| {
        RusshConnectionManager::with_auth_prompter(resolver, prompter).expect("manager")
    })
}

fn fixture_built(
    addr: SocketAddr,
    password: &str,
    build_manager: impl FnOnce(Arc<RepositoryAuthResolver>) -> RusshConnectionManager,
) -> Fixture {
    host_key_policy_insecure();
    let host_id = HostId::new();
    let host = Host::create(
        host_id,
        NewHost {
            name: "integration".into(),
            hostname: "127.0.0.1".into(),
            port: Some(addr.port()),
            username: USER.into(),
            auth: AuthMethod::Password,
            tags: vec![],
            group: None,
            jump_host_id: None,
            shell_enabled: true,
        },
        Utc::now(),
    )
    .expect("test host");

    let hosts = Arc::new(MemoryHosts(Mutex::new(HashMap::from([(host_id, host.clone())]))));
    let secrets =
        Arc::new(MemorySecrets(Mutex::new(HashMap::from([(host_id, password.to_owned())]))));
    let resolver = Arc::new(RepositoryAuthResolver::new(hosts, secrets));
    let manager = Arc::new(build_manager(resolver));

    Fixture {
        manager,
        key: SshConnectionKey {
            host_id,
            hostname: "127.0.0.1".into(),
            port: addr.port(),
            username: USER.into(),
            auth_kind: arka_application::SshAuthKind::Password,
        },
        host,
    }
}

/// Target host whose `jump_host_id` points at a second embedded server.
fn fixture_with_jump(jump_addr: SocketAddr, target_addr: SocketAddr) -> Fixture {
    host_key_policy_insecure();
    let jump_id = HostId::new();
    let jump = Host::create(
        jump_id,
        NewHost {
            name: "jump".into(),
            hostname: "127.0.0.1".into(),
            port: Some(jump_addr.port()),
            username: USER.into(),
            auth: AuthMethod::Password,
            tags: vec![],
            group: None,
            jump_host_id: None,
            shell_enabled: true,
        },
        Utc::now(),
    )
    .expect("jump host");
    let target_id = HostId::new();
    let target = Host::create(
        target_id,
        NewHost {
            name: "target".into(),
            hostname: "127.0.0.1".into(),
            port: Some(target_addr.port()),
            username: USER.into(),
            auth: AuthMethod::Password,
            tags: vec![],
            group: None,
            jump_host_id: Some(jump_id),
            shell_enabled: true,
        },
        Utc::now(),
    )
    .expect("target host");

    let hosts = Arc::new(MemoryHosts(Mutex::new(HashMap::from([
        (jump_id, jump),
        (target_id, target.clone()),
    ]))));
    let secrets = Arc::new(MemorySecrets(Mutex::new(HashMap::from([
        (jump_id, PASSWORD.to_owned()),
        (target_id, PASSWORD.to_owned()),
    ]))));
    let resolver = Arc::new(RepositoryAuthResolver::new(hosts, secrets));
    let manager = Arc::new(RusshConnectionManager::new(resolver).expect("manager"));

    Fixture {
        manager,
        key: SshConnectionKey {
            host_id: target_id,
            hostname: "127.0.0.1".into(),
            port: target_addr.port(),
            username: USER.into(),
            auth_kind: arka_application::SshAuthKind::Password,
        },
        host: target,
    }
}

/// Answers the first challenge with the fixed OTP. Returns whether `respond`
/// found the pending id.
fn answer_with_otp(
    requests: std::sync::mpsc::Receiver<arka_infrastructure::AuthPromptRequest>,
    handle: AuthPromptHandle,
) -> std::thread::JoinHandle<bool> {
    std::thread::spawn(move || {
        let request = requests.recv_timeout(Duration::from_secs(10)).expect("el prompt llega");
        assert_eq!(request.prompts.len(), 1, "el servidor pide exactamente un campo");
        assert!(!request.prompts[0].echo, "el OTP no debe mostrarse en claro");
        assert!(
            request.instructions.contains("código"),
            "instructions inesperadas: {}",
            request.instructions
        );
        handle.respond(request.id, vec![Zeroizing::new(OTP.to_string())])
    })
}

/// Cancels the first challenge, as the user closing the modal would.
fn cancel_first_prompt(
    requests: std::sync::mpsc::Receiver<arka_infrastructure::AuthPromptRequest>,
    handle: AuthPromptHandle,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let request = requests.recv_timeout(Duration::from_secs(10)).expect("el prompt llega");
        assert!(handle.cancel(request.id), "cancelar un id pendiente debe funcionar");
    })
}

fn drain_until_eof(
    receiver: &std::sync::mpsc::Receiver<SshChannelEvent>,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let deadline = std::time::Instant::now() + timeout;
    let mut data = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err("timeout esperando EOF del canal SSH".into());
        }
        match receiver.recv_timeout(remaining) {
            Ok(SshChannelEvent::Connected) => {}
            Ok(SshChannelEvent::Data(chunk)) => data.extend_from_slice(&chunk),
            Ok(SshChannelEvent::ExitStatus(_)) | Ok(SshChannelEvent::Eof) => return Ok(data),
            Ok(SshChannelEvent::Error(message)) => return Err(message),
            Err(error) => return Err(format!("canal SSH: {error}")),
        }
    }
}

#[test]
fn exec_channel_roundtrips_over_real_ssh() {
    let server = start_server();
    let fixture = fixture(server.addr);

    let (_channel, receiver) = fixture
        .manager
        .open_channel(&fixture.key, SshChannelRequest::Exec { command: "echo".into() })
        .expect("abrir exec");

    let data = drain_until_eof(&receiver, Duration::from_secs(10)).expect("salida de exec");
    let text = String::from_utf8_lossy(&data);
    assert!(text.contains(EXEC_MARKER), "salida inesperada: {text:?}");
}

#[test]
fn shell_channel_receives_a_pty_and_echoes() {
    let server = start_server();
    let fixture = fixture(server.addr);

    let (channel, receiver) = fixture
        .manager
        .open_channel(&fixture.key, SshChannelRequest::Shell { cols: 80, rows: 24 })
        .expect("abrir shell");

    let mut seen = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut sent = false;
    while std::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match receiver.recv_timeout(remaining) {
            Ok(SshChannelEvent::Connected) => {
                if !sent {
                    fixture.manager.write(channel, b"ping\n").expect("escribir en el shell");
                    sent = true;
                }
            }
            Ok(SshChannelEvent::Data(chunk)) => {
                seen.extend_from_slice(&chunk);
                if String::from_utf8_lossy(&seen).contains("echo:ping") {
                    break;
                }
            }
            Ok(SshChannelEvent::Error(message)) => panic!("error de shell: {message}"),
            Ok(SshChannelEvent::ExitStatus(_)) | Ok(SshChannelEvent::Eof) => break,
            Err(error) => panic!("shell SSH: {error}"),
        }
    }

    let text = String::from_utf8_lossy(&seen);
    assert!(text.contains("echo:ping"), "sin eco del shell: {text:?}");
    let _ = fixture.manager.close_channel(channel);
}

#[test]
fn wrong_password_is_rejected() {
    let server = start_server();
    let fixture = fixture_with_password(server.addr, "wrong-password");

    let (_channel, receiver) = fixture
        .manager
        .open_channel(&fixture.key, SshChannelRequest::Exec { command: "echo".into() })
        .expect("open_channel returns before auth completes");

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut rejected = false;
    while std::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match receiver.recv_timeout(remaining) {
            Ok(SshChannelEvent::Error(_)) | Ok(SshChannelEvent::Eof) => {
                rejected = true;
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert!(rejected, "el servidor debía rechazar la contraseña");
}

#[test]
fn sftp_subsystem_rejection_is_reported() {
    let server = start_server();
    let fixture = fixture(server.addr);
    let transfer = RusshSftpTransfer::new(Arc::clone(&fixture.manager));

    let error =
        transfer.list(&fixture.host, "/").expect_err("el servidor rechaza el subsistema SFTP");

    assert!(error.to_string().contains("SFTP"), "el error debe nombrar el subsistema: {error}");
}

#[test]
fn keyboard_interactive_otp_opens_a_session() {
    let server = start_server();
    let (prompter, handle, requests) = auth_prompt_channel_with_timeout(Duration::from_secs(10));
    let responder = answer_with_otp(requests, handle);

    // The password is wrong, so the OTP challenge is the only way in: this
    // exercises the real keyboard-interactive roundtrip.
    let fixture = fixture_with_auth_prompter(server.addr, "wrong-password", prompter);
    let (_channel, receiver) = fixture
        .manager
        .open_channel(&fixture.key, SshChannelRequest::Exec { command: "echo".into() })
        .expect("abrir exec");

    let data = drain_until_eof(&receiver, Duration::from_secs(10)).expect("salida de exec");
    assert!(
        String::from_utf8_lossy(&data).contains(EXEC_MARKER),
        "el canal debía abrirse tras responder el OTP"
    );
    assert!(responder.join().expect("responder termina"), "el id pendiente debe responderse");
}

#[test]
fn cancelled_keyboard_interactive_reports_a_spanish_error() {
    let server = start_server();
    let (prompter, handle, requests) = auth_prompt_channel_with_timeout(Duration::from_secs(10));
    let responder = cancel_first_prompt(requests, handle);

    let fixture = fixture_with_auth_prompter(server.addr, "wrong-password", prompter);
    let (_channel, receiver) = fixture
        .manager
        .open_channel(&fixture.key, SshChannelRequest::Exec { command: "echo".into() })
        .expect("abrir exec");

    let error = drain_until_eof(&receiver, Duration::from_secs(10))
        .expect_err("cancelar el OTP no puede abrir la sesión");
    assert!(error.contains("interactiva"), "el error debe nombrar la autenticación: {error}");
    assert!(
        error.contains("canceló") || error.contains("tiempo límite"),
        "el error debe explicar la cancelación o el tiempo agotado: {error}"
    );
    responder.join().expect("responder termina");
}

#[test]
fn keyboard_interactive_without_prompter_fails_clearly() {
    let server = start_server();
    // A manager without a prompter (headless) must fail closed, not hang.
    let fixture = fixture_with_password(server.addr, "wrong-password");
    let (_channel, receiver) = fixture
        .manager
        .open_channel(&fixture.key, SshChannelRequest::Exec { command: "echo".into() })
        .expect("abrir exec");

    let error = drain_until_eof(&receiver, Duration::from_secs(10))
        .expect_err("sin prompter el OTP no puede responderse");
    assert!(error.contains("interactiva"), "el error debe nombrar la autenticación: {error}");
    assert!(
        error.contains("interfaz"),
        "el error debe decir que no hay interfaz disponible: {error}"
    );
}

#[test]
fn jump_host_proxies_the_target_handshake() {
    let target = start_server();
    let jump = start_server();
    let fixture = fixture_with_jump(jump.addr, target.addr);

    let (_channel, receiver) = fixture
        .manager
        .open_channel(&fixture.key, SshChannelRequest::Exec { command: "echo".into() })
        .expect("abrir exec a través del bastión");

    let data = drain_until_eof(&receiver, Duration::from_secs(15)).expect("salida por el bastión");
    let text = String::from_utf8_lossy(&data);
    assert!(text.contains(EXEC_MARKER), "salida inesperada: {text:?}");
}

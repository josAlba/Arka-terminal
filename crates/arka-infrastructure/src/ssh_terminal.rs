//! Interactive SSH shell adapter.
//!
//! This is a thin adapter over the application port
//! [`SshConnectionManager`] (ADR 0007): it maps a `SessionId` to the manager's
//! [`SshChannelId`], forwards channel events to the UI and delegates writes,
//! resizes and closes. It owns no runtime and never authenticates by itself.
//!
//! A transport watcher subscribes to [`SshConnectionManager::subscribe_transport`]
//! and replays live shell sessions when the manager restores a transport:
//! `Reconnecting` marks the tab, a later `Connected` reopens a fresh shell
//! channel with the last known size and `Failed` fails the tab for good. The
//! remote process state is **not** preserved: a replay starts a new shell.

use std::{
    collections::HashMap,
    sync::{
        mpsc::{self, Receiver, Sender},
        Arc, Mutex, MutexGuard,
    },
};

use arka_application::{
    RemoteAuth, SshAuthKind, SshChannelEvent, SshChannelId, SshChannelRequest, SshConnectionKey,
    SshConnectionManager, SshManagerError, SshTransportState, TerminalBackend, TerminalError,
    TerminalEvent, TerminalSpec,
};
use arka_domain::SessionId;

/// One live shell session owned by the backend.
struct SessionEntry {
    key: SshConnectionKey,
    /// Last known channel request; resizes update the shell dimensions so a
    /// replay reopens the PTY at the current size.
    request: SshChannelRequest,
    channel: SshChannelId,
    /// Fan-out handle shared with the per-channel forwarder and the watcher.
    events: Sender<TerminalEvent>,
    /// `true` between the manager's `Reconnecting` and its next `Connected`.
    reconnecting: bool,
    /// Set when the transport failed for good: the watcher must not replay it.
    closed: bool,
}

type Sessions = Arc<Mutex<HashMap<SessionId, SessionEntry>>>;

/// Interactive SSH shell adapter built on the shared connection manager.
pub struct SshTerminalBackend {
    manager: Arc<dyn SshConnectionManager>,
    sessions: Sessions,
}

impl SshTerminalBackend {
    #[must_use]
    pub fn new(manager: Arc<dyn SshConnectionManager>) -> Self {
        let sessions: Sessions = Arc::new(Mutex::new(HashMap::new()));
        // Subscribe on the caller thread so no transport state published after
        // `new` returns can slip past the watcher.
        let states = manager.subscribe_transport();
        let watcher_manager = Arc::clone(&manager);
        let watcher_sessions = Arc::clone(&sessions);
        // The watcher only drains manager events; if the thread cannot start the
        // backend still works and simply never replays a transport.
        let _ = std::thread::Builder::new()
            .name("arka-ssh-watch".to_string())
            .spawn(move || transport_watcher(watcher_manager, watcher_sessions, states));
        Self { manager, sessions }
    }
}

impl TerminalBackend for SshTerminalBackend {
    fn open(
        &self,
        session_id: SessionId,
        spec: TerminalSpec,
    ) -> Result<Receiver<TerminalEvent>, TerminalError> {
        let TerminalSpec::Remote { host_id, hostname, port, username, auth, cols, rows } = spec
        else {
            return Err(TerminalError::new("SshTerminalBackend solo acepta TerminalSpec::Remote"));
        };

        let auth_kind = match &auth {
            RemoteAuth::Password(_) => SshAuthKind::Password,
            RemoteAuth::PrivateKey { .. } => SshAuthKind::PrivateKey,
            RemoteAuth::Agent => SshAuthKind::Agent,
        };
        let key = SshConnectionKey { host_id, hostname, port, username, auth_kind };
        let request = SshChannelRequest::Shell { cols: cols.max(1), rows: rows.max(1) };

        let (channel, channel_rx) = self
            .manager
            .open_channel_with_auth(&key, &auth, request.clone())
            .map_err(|error| TerminalError::new(error.to_string()))?;

        let (events_tx, events_rx) = mpsc::channel();
        lock_sessions(&self.sessions).insert(
            session_id,
            SessionEntry {
                key: key.clone(),
                request,
                channel,
                events: events_tx.clone(),
                reconnecting: false,
                closed: false,
            },
        );

        if let Err(error) = spawn_forwarder(
            Arc::clone(&self.manager),
            Arc::clone(&self.sessions),
            session_id,
            key,
            channel,
            channel_rx,
            events_tx,
        ) {
            lock_sessions(&self.sessions).remove(&session_id);
            let _ = self.manager.close_channel(channel);
            return Err(TerminalError::new(format!(
                "no se pudo iniciar el hilo de eventos SSH: {error}"
            )));
        }

        Ok(events_rx)
    }

    fn write(&self, session_id: SessionId, data: &[u8]) -> Result<(), TerminalError> {
        let channel = {
            let mut sessions = lock_sessions(&self.sessions);
            let entry = sessions
                .get_mut(&session_id)
                .ok_or_else(|| TerminalError::not_found(session_id))?;
            if entry.reconnecting {
                // The transport is down: fail loudly instead of silently
                // dropping a command the chat already displayed.
                return Err(TerminalError::new("sin conexión SSH: el comando no se envió"));
            }
            entry.channel
        };
        self.manager
            .write(channel, data)
            .map_err(|error| TerminalError::new(manager_message(error)))
    }

    fn resize(&self, session_id: SessionId, cols: u16, rows: u16) -> Result<(), TerminalError> {
        let (channel, reconnecting) = {
            let mut sessions = lock_sessions(&self.sessions);
            let entry = sessions
                .get_mut(&session_id)
                .ok_or_else(|| TerminalError::not_found(session_id))?;
            if let SshChannelRequest::Shell { cols: stored_cols, rows: stored_rows } =
                &mut entry.request
            {
                *stored_cols = cols.max(1);
                *stored_rows = rows.max(1);
            }
            (entry.channel, entry.reconnecting)
        };
        if reconnecting {
            // Remembered for the replay, nothing to resize on a dead channel.
            return Ok(());
        }
        self.manager
            .resize(channel, cols.max(1), rows.max(1))
            .map_err(|error| TerminalError::new(manager_message(error)))
    }

    fn close(&self, session_id: SessionId) -> Result<(), TerminalError> {
        let entry = lock_sessions(&self.sessions)
            .remove(&session_id)
            .ok_or_else(|| TerminalError::not_found(session_id))?;
        match self.manager.close_channel(entry.channel) {
            // The channel task may already have ended; closing is idempotent.
            Ok(()) | Err(SshManagerError::ChannelClosed(_)) => Ok(()),
            Err(error) => Err(TerminalError::new(error.to_string())),
        }
    }
}

/// Locks the session registry, recovering from a poisoned mutex.
///
/// A poisoned mutex only means another thread panicked while holding it; the
/// map is plain data and stays usable, so recovering beats panicking in
/// production (same rationale as `ssh_manager::lock`).
fn lock_sessions(
    sessions: &Mutex<HashMap<SessionId, SessionEntry>>,
) -> MutexGuard<'_, HashMap<SessionId, SessionEntry>> {
    match sessions.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Spawns the event forwarder for one channel.
fn spawn_forwarder(
    manager: Arc<dyn SshConnectionManager>,
    sessions: Sessions,
    session_id: SessionId,
    key: SshConnectionKey,
    channel_id: SshChannelId,
    channel: Receiver<SshChannelEvent>,
    events: Sender<TerminalEvent>,
) -> std::io::Result<()> {
    std::thread::Builder::new().name("arka-ssh-events".to_string()).spawn(move || {
        forward(manager, sessions, session_id, key, channel_id, channel, events);
    })?;
    Ok(())
}

/// Watches transport states and replays live shells after a reconnect.
///
/// The thread ends when the manager drops its subscriber (backend dropped).
fn transport_watcher(
    manager: Arc<dyn SshConnectionManager>,
    sessions: Sessions,
    states: Receiver<(SshConnectionKey, SshTransportState)>,
) {
    for (key, state) in states {
        match state {
            SshTransportState::Reconnecting { attempt, retry_in_ms } => {
                mark_reconnecting(&sessions, &key, attempt, retry_in_ms);
            }
            SshTransportState::Connected => replay_sessions(&manager, &sessions, &key),
            SshTransportState::Failed(message) => fail_sessions(&sessions, &key, &message),
            // The supervisor immediately follows `Disconnected` with
            // `Reconnecting`, which owns the per-tab status.
            SshTransportState::Disconnected => {}
        }
    }
}

/// Tells every live session of `key` that its transport is being retried.
fn mark_reconnecting(
    sessions: &Mutex<HashMap<SessionId, SessionEntry>>,
    key: &SshConnectionKey,
    attempt: u32,
    retry_in_ms: u64,
) {
    for entry in lock_sessions(sessions).values_mut() {
        if entry.key == *key && !entry.closed {
            entry.reconnecting = true;
            let _ = entry.events.send(TerminalEvent::Reconnecting { attempt, retry_in_ms });
        }
    }
}

/// Fails every live session of `key`: no replay will follow.
fn fail_sessions(
    sessions: &Mutex<HashMap<SessionId, SessionEntry>>,
    key: &SshConnectionKey,
    message: &str,
) {
    for entry in lock_sessions(sessions).values_mut() {
        if entry.key == *key && !entry.closed {
            entry.closed = true;
            entry.reconnecting = false;
            let _ = entry.events.send(TerminalEvent::Error(message.to_string()));
            let _ = entry.events.send(TerminalEvent::Disconnected { reason: None });
        }
    }
}

/// Reopens one shell channel per session waiting on `key`.
///
/// The session list is snapshotted before opening channels so the registry lock
/// is never held across `open_channel`. A session closed while its channel was
/// opening is skipped and its fresh channel is closed again.
fn replay_sessions(
    manager: &Arc<dyn SshConnectionManager>,
    sessions: &Sessions,
    key: &SshConnectionKey,
) {
    let pending: Vec<(SessionId, SshChannelRequest, Sender<TerminalEvent>)> =
        lock_sessions(sessions)
            .iter()
            .filter(|(_, entry)| entry.key == *key && entry.reconnecting && !entry.closed)
            .map(|(id, entry)| (*id, entry.request.clone(), entry.events.clone()))
            .collect();

    for (session_id, request, events) in pending {
        match manager.open_channel(key, request) {
            Ok((channel, receiver)) => {
                let previous = {
                    let mut entries = lock_sessions(sessions);
                    match entries.get_mut(&session_id) {
                        Some(entry) if entry.key == *key && !entry.closed => {
                            let previous = entry.channel;
                            entry.channel = channel;
                            entry.reconnecting = false;
                            Some(previous)
                        }
                        _ => None,
                    }
                };
                let Some(previous) = previous else {
                    // Closed while replaying: the new channel has no consumer.
                    let _ = manager.close_channel(channel);
                    continue;
                };
                if previous != channel {
                    let _ = manager.close_channel(previous);
                }
                if spawn_forwarder(
                    Arc::clone(manager),
                    Arc::clone(sessions),
                    session_id,
                    key.clone(),
                    channel,
                    receiver,
                    events.clone(),
                )
                .is_err()
                {
                    let _ = manager.close_channel(channel);
                    if let Some(entry) = lock_sessions(sessions).get_mut(&session_id) {
                        entry.reconnecting = true;
                    }
                    let _ = events.send(TerminalEvent::Error(
                        "no se pudo iniciar el hilo de eventos SSH".to_string(),
                    ));
                }
            }
            Err(error) => {
                // Stay in `reconnecting`: the manager publishes the next state.
                let _ = events.send(TerminalEvent::Error(error.to_string()));
            }
        }
    }
}

/// Keeps the historical user-facing message for a dead channel.
fn manager_message(error: SshManagerError) -> String {
    match error {
        SshManagerError::ChannelClosed(_) => "la sesión SSH ya está cerrada".to_string(),
        other => other.to_string(),
    }
}

/// Whether the manager already owns the end-of-channel state for `key`.
///
/// `Reconnecting`, `Disconnected` and `Failed` mean the transport dropped, not
/// that the user's shell exited: the watcher reports those, so the forwarder
/// must stay silent to avoid closing the tab mid-reconnect. An unknown state
/// (fake manager without transport tracking) behaves like a normal shell exit.
fn transport_owns_disconnect(manager: &dyn SshConnectionManager, key: &SshConnectionKey) -> bool {
    matches!(
        manager.transport_state(key),
        Some(
            SshTransportState::Reconnecting { .. }
                | SshTransportState::Disconnected
                | SshTransportState::Failed(_)
        )
    )
}

/// Maps manager events to terminal events until the channel ends.
fn forward(
    manager: Arc<dyn SshConnectionManager>,
    sessions: Sessions,
    session_id: SessionId,
    key: SshConnectionKey,
    channel_id: SshChannelId,
    channel: Receiver<SshChannelEvent>,
    events: Sender<TerminalEvent>,
) {
    let is_current = || {
        lock_sessions(&sessions)
            .get(&session_id)
            .is_some_and(|entry| entry.channel == channel_id && !entry.closed)
    };

    for event in channel {
        if !is_current() {
            // A replayed channel replaced this one: ignore its late events.
            return;
        }
        let mapped = match event {
            SshChannelEvent::Connected => TerminalEvent::Connected,
            SshChannelEvent::Data(data) => TerminalEvent::Data(data),
            SshChannelEvent::ExitStatus(code) => TerminalEvent::Disconnected {
                reason: Some(format!("la sesión SSH terminó con código {code}")),
            },
            SshChannelEvent::Eof => break,
            SshChannelEvent::Error(message) => TerminalEvent::Error(message),
        };
        let finished = matches!(&mapped, TerminalEvent::Disconnected { .. });
        if events.send(mapped).is_err() || finished {
            return;
        }
    }

    // The channel ended without an exit status. During a transport failure the
    // watcher owns the tab status; otherwise this was a normal shell exit.
    if is_current() && !transport_owns_disconnect(manager.as_ref(), &key) {
        let _ = events.send(TerminalEvent::Disconnected { reason: None });
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::mpsc::Sender,
        time::{Duration, Instant},
    };

    use arka_domain::HostId;

    use super::*;

    #[derive(Default)]
    struct FakeManager {
        state: Mutex<FakeState>,
    }

    #[derive(Default)]
    struct FakeState {
        next: u64,
        requests: Vec<(SshConnectionKey, SshChannelRequest)>,
        auths: Vec<(SshConnectionKey, RemoteAuth)>,
        channels: HashMap<SshChannelId, Sender<SshChannelEvent>>,
        writes: Vec<(SshChannelId, Vec<u8>)>,
        resizes: Vec<(SshChannelId, u16, u16)>,
        closed: Vec<SshChannelId>,
        transport: HashMap<SshConnectionKey, SshTransportState>,
        subscribers: Vec<Sender<(SshConnectionKey, SshTransportState)>>,
    }

    impl FakeManager {
        fn emit(&self, channel: SshChannelId, event: SshChannelEvent) {
            self.state
                .lock()
                .unwrap()
                .channels
                .get(&channel)
                .expect("canal abierto")
                .send(event)
                .expect("receptor vivo");
        }

        fn publish(&self, key: &SshConnectionKey, state: SshTransportState) {
            let mut inner = self.state.lock().unwrap();
            inner.transport.insert(key.clone(), state.clone());
            inner.subscribers.retain(|sender| sender.send((key.clone(), state.clone())).is_ok());
        }

        fn last_channel(&self) -> SshChannelId {
            self.state.lock().unwrap().channels.keys().copied().max().expect("algún canal abierto")
        }

        fn requests(&self) -> Vec<(SshConnectionKey, SshChannelRequest)> {
            self.state.lock().unwrap().requests.clone()
        }

        fn writes(&self) -> Vec<(SshChannelId, Vec<u8>)> {
            self.state.lock().unwrap().writes.clone()
        }

        fn auths(&self) -> Vec<(SshConnectionKey, RemoteAuth)> {
            self.state.lock().unwrap().auths.clone()
        }

        fn resizes(&self) -> Vec<(SshChannelId, u16, u16)> {
            self.state.lock().unwrap().resizes.clone()
        }

        fn closed(&self) -> Vec<SshChannelId> {
            self.state.lock().unwrap().closed.clone()
        }
    }

    impl SshConnectionManager for FakeManager {
        fn open_channel(
            &self,
            key: &SshConnectionKey,
            request: SshChannelRequest,
        ) -> Result<(SshChannelId, Receiver<SshChannelEvent>), SshManagerError> {
            let (tx, rx) = mpsc::channel();
            let mut state = self.state.lock().unwrap();
            state.next += 1;
            let id = SshChannelId::new(state.next);
            state.requests.push((key.clone(), request));
            state.channels.insert(id, tx);
            Ok((id, rx))
        }

        fn open_channel_with_auth(
            &self,
            key: &SshConnectionKey,
            auth: &RemoteAuth,
            request: SshChannelRequest,
        ) -> Result<(SshChannelId, Receiver<SshChannelEvent>), SshManagerError> {
            self.state.lock().unwrap().auths.push((key.clone(), auth.clone()));
            self.open_channel(key, request)
        }

        fn write(&self, channel: SshChannelId, data: &[u8]) -> Result<(), SshManagerError> {
            let mut state = self.state.lock().unwrap();
            if !state.channels.contains_key(&channel) {
                return Err(SshManagerError::ChannelClosed(channel));
            }
            state.writes.push((channel, data.to_vec()));
            Ok(())
        }

        fn resize(
            &self,
            channel: SshChannelId,
            cols: u16,
            rows: u16,
        ) -> Result<(), SshManagerError> {
            let mut state = self.state.lock().unwrap();
            if !state.channels.contains_key(&channel) {
                return Err(SshManagerError::ChannelClosed(channel));
            }
            state.resizes.push((channel, cols, rows));
            Ok(())
        }

        fn close_channel(&self, channel: SshChannelId) -> Result<(), SshManagerError> {
            let mut state = self.state.lock().unwrap();
            state.channels.remove(&channel).ok_or(SshManagerError::ChannelClosed(channel))?;
            state.closed.push(channel);
            Ok(())
        }

        fn transport_state(&self, key: &SshConnectionKey) -> Option<SshTransportState> {
            self.state.lock().unwrap().transport.get(key).cloned()
        }

        fn subscribe_transport(&self) -> Receiver<(SshConnectionKey, SshTransportState)> {
            let (tx, rx) = mpsc::channel();
            self.state.lock().unwrap().subscribers.push(tx);
            rx
        }
    }

    fn remote_spec(host_id: HostId) -> TerminalSpec {
        TerminalSpec::Remote {
            host_id,
            hostname: "srv.example.com".to_string(),
            port: 2222,
            username: "deploy".to_string(),
            auth: RemoteAuth::Password("secreto".to_string().into()),
            cols: 100,
            rows: 30,
        }
    }

    fn backend() -> (Arc<FakeManager>, SshTerminalBackend) {
        let fake = Arc::new(FakeManager::default());
        (Arc::clone(&fake), SshTerminalBackend::new(fake))
    }

    fn key_of(fake: &FakeManager) -> SshConnectionKey {
        fake.requests().first().expect("alguna petición").0.clone()
    }

    /// Waits up to one second for `predicate`, so watcher-thread work is not
    /// asserted before it runs.
    fn wait_for(predicate: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(1);
        while !predicate() {
            assert!(Instant::now() < deadline, "la condición no se cumplió a tiempo");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn rejects_local_specs() {
        let (_fake, backend) = backend();
        let spec =
            TerminalSpec::Local { shell: "/bin/sh".to_string(), cwd: None, cols: 80, rows: 24 };

        let error = backend.open(SessionId::new(), spec).unwrap_err();
        assert_eq!(error.0, "SshTerminalBackend solo acepta TerminalSpec::Remote");
    }

    #[test]
    fn maps_remote_spec_to_a_shell_channel_and_forwards_events() {
        let host_id = HostId::new();
        let (fake, backend) = backend();
        let session = SessionId::new();

        let started = Instant::now();
        let events = backend.open(session, remote_spec(host_id)).expect("abrir sesión");
        assert!(started.elapsed() < Duration::from_millis(500), "open bloqueó al llamante");

        let requests = fake.requests();
        let (key, request) = &requests[0];
        assert_eq!(key.host_id, host_id);
        assert_eq!(key.hostname, "srv.example.com");
        assert_eq!(key.port, 2222);
        assert_eq!(key.username, "deploy");
        assert_eq!(key.auth_kind, SshAuthKind::Password);
        assert_eq!(request, &SshChannelRequest::Shell { cols: 100, rows: 30 });

        let channel = fake.last_channel();
        fake.emit(channel, SshChannelEvent::Connected);
        fake.emit(channel, SshChannelEvent::Data(b"hola\n".to_vec()));

        assert_eq!(events.recv_timeout(Duration::from_secs(1)).unwrap(), TerminalEvent::Connected);
        assert_eq!(
            events.recv_timeout(Duration::from_secs(1)).unwrap(),
            TerminalEvent::Data(b"hola\n".to_vec())
        );
    }

    #[test]
    fn open_passes_the_spec_auth_to_the_manager() {
        let (fake, backend) = backend();
        let session = SessionId::new();
        let spec = remote_spec(HostId::new());

        backend.open(session, spec.clone()).expect("abrir sesión");

        let auths = fake.auths();
        assert_eq!(auths.len(), 1, "el backend no debe depender del resolver del gestor");
        assert_eq!(
            auths[0].1,
            RemoteAuth::Password("secreto".to_string().into()),
            "el auth del spec debe llegar al gestor"
        );
    }

    #[test]
    fn delegates_write_and_resize_through_the_session_mapping() {
        let (fake, backend) = backend();
        let session = SessionId::new();
        backend.open(session, remote_spec(HostId::new())).expect("abrir sesión");
        let channel = fake.last_channel();

        backend.write(session, b"ls\n").expect("escribir");
        backend.resize(session, 120, 40).expect("redimensionar");

        assert_eq!(fake.writes(), vec![(channel, b"ls\n".to_vec())]);
        assert_eq!(fake.resizes(), vec![(channel, 120, 40)]);
    }

    #[test]
    fn close_closes_the_channel_and_removes_the_mapping() {
        let (fake, backend) = backend();
        let session = SessionId::new();
        backend.open(session, remote_spec(HostId::new())).expect("abrir sesión");
        let channel = fake.last_channel();

        backend.close(session).expect("cerrar");
        assert_eq!(fake.closed(), vec![channel]);
        assert_eq!(backend.write(session, b"x").unwrap_err(), TerminalError::not_found(session));
        assert_eq!(backend.close(session).unwrap_err(), TerminalError::not_found(session));
    }

    #[test]
    fn exit_status_and_eof_become_disconnected_events() {
        let (fake, first_backend) = backend();
        let session = SessionId::new();
        let events = first_backend.open(session, remote_spec(HostId::new())).expect("abrir sesión");
        let channel = fake.last_channel();

        fake.emit(channel, SshChannelEvent::ExitStatus(3));
        assert_eq!(
            events.recv_timeout(Duration::from_secs(1)).unwrap(),
            TerminalEvent::Disconnected {
                reason: Some("la sesión SSH terminó con código 3".to_string()),
            }
        );

        let (fake, second_backend) = backend();
        let session = SessionId::new();
        let events =
            second_backend.open(session, remote_spec(HostId::new())).expect("abrir sesión");
        let channel = fake.last_channel();

        fake.emit(channel, SshChannelEvent::Eof);
        assert_eq!(
            events.recv_timeout(Duration::from_secs(1)).unwrap(),
            TerminalEvent::Disconnected { reason: None }
        );
    }

    #[test]
    fn reconnecting_marks_the_tab_and_connected_replays_the_shell() {
        let (fake, backend) = backend();
        let session = SessionId::new();
        let events = backend.open(session, remote_spec(HostId::new())).expect("abrir sesión");
        let old_channel = fake.last_channel();
        fake.emit(old_channel, SshChannelEvent::Connected);
        assert_eq!(events.recv_timeout(Duration::from_secs(1)).unwrap(), TerminalEvent::Connected);
        let key = key_of(&fake);
        fake.publish(&key, SshTransportState::Connected);

        fake.publish(&key, SshTransportState::Reconnecting { attempt: 2, retry_in_ms: 1_000 });
        assert_eq!(
            events.recv_timeout(Duration::from_secs(1)).unwrap(),
            TerminalEvent::Reconnecting { attempt: 2, retry_in_ms: 1_000 }
        );
        assert_eq!(fake.requests().len(), 1, "reconectar aún no abre canales");

        fake.publish(&key, SshTransportState::Connected);
        wait_for(|| fake.requests().len() == 2);

        let replayed = &fake.requests()[1];
        assert_eq!(replayed.0, key);
        assert_eq!(replayed.1, SshChannelRequest::Shell { cols: 100, rows: 30 });

        // The replayed channel is a fresh shell: its events reach the tab and
        // writes follow the new channel id.
        let new_channel = fake.last_channel();
        assert_ne!(old_channel, new_channel);
        fake.emit(new_channel, SshChannelEvent::Connected);
        assert_eq!(events.recv_timeout(Duration::from_secs(1)).unwrap(), TerminalEvent::Connected);

        backend.write(session, b"pwd\n").expect("escribir tras reconectar");
        assert_eq!(fake.writes(), vec![(new_channel, b"pwd\n".to_vec())]);
    }

    #[test]
    fn writes_fail_and_resize_is_buffered_while_reconnecting() {
        let (fake, backend) = backend();
        let session = SessionId::new();
        let events = backend.open(session, remote_spec(HostId::new())).expect("abrir sesión");
        let key = key_of(&fake);

        fake.publish(&key, SshTransportState::Reconnecting { attempt: 1, retry_in_ms: 500 });
        assert_eq!(
            events.recv_timeout(Duration::from_secs(1)).unwrap(),
            TerminalEvent::Reconnecting { attempt: 1, retry_in_ms: 500 }
        );

        let error = backend.write(session, b"noop\n").expect_err("escribir sin transporte");
        assert!(error.to_string().contains("sin conexión"), "error inesperado: {error}");
        backend.resize(session, 120, 40).expect("redimensionar sin transporte");
        assert!(fake.writes().is_empty(), "un transporte caído no recibe datos");
        assert!(fake.resizes().is_empty(), "un canal muerto no se redimensiona");

        fake.publish(&key, SshTransportState::Connected);
        wait_for(|| fake.requests().len() == 2);
        assert_eq!(
            fake.requests()[1].1,
            SshChannelRequest::Shell { cols: 120, rows: 40 },
            "el replay debe conservar el último tamaño"
        );
    }

    #[test]
    fn eof_while_reconnecting_does_not_close_the_tab() {
        let (fake, backend) = backend();
        let session = SessionId::new();
        let events = backend.open(session, remote_spec(HostId::new())).expect("abrir sesión");
        let old_channel = fake.last_channel();
        let key = key_of(&fake);

        fake.publish(&key, SshTransportState::Reconnecting { attempt: 1, retry_in_ms: 200 });
        assert_eq!(
            events.recv_timeout(Duration::from_secs(1)).unwrap(),
            TerminalEvent::Reconnecting { attempt: 1, retry_in_ms: 200 }
        );

        fake.emit(old_channel, SshChannelEvent::Eof);
        assert!(
            events.recv_timeout(Duration::from_millis(150)).is_err(),
            "el fin del canal muerto no debe cerrar la pestaña"
        );

        fake.publish(&key, SshTransportState::Connected);
        wait_for(|| fake.requests().len() == 2);
    }

    #[test]
    fn failed_transport_fails_the_tab_and_stops_replaying() {
        let (fake, backend) = backend();
        let session = SessionId::new();
        let events = backend.open(session, remote_spec(HostId::new())).expect("abrir sesión");
        let key = key_of(&fake);

        fake.publish(&key, SshTransportState::Reconnecting { attempt: 1, retry_in_ms: 100 });
        assert_eq!(
            events.recv_timeout(Duration::from_secs(1)).unwrap(),
            TerminalEvent::Reconnecting { attempt: 1, retry_in_ms: 100 }
        );

        fake.publish(&key, SshTransportState::Failed("sin ruta al host".to_string()));
        assert_eq!(
            events.recv_timeout(Duration::from_secs(1)).unwrap(),
            TerminalEvent::Error("sin ruta al host".to_string())
        );
        assert_eq!(
            events.recv_timeout(Duration::from_secs(1)).unwrap(),
            TerminalEvent::Disconnected { reason: None }
        );

        fake.publish(&key, SshTransportState::Connected);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(fake.requests().len(), 1, "una sesión fallida no se reproduce");
        assert_eq!(fake.closed(), Vec::<SshChannelId>::new(), "el canal muerto no se reabre");
    }

    #[test]
    fn a_closed_tab_is_not_replayed() {
        let (fake, backend) = backend();
        let session = SessionId::new();
        let _events = backend.open(session, remote_spec(HostId::new())).expect("abrir sesión");
        let key = key_of(&fake);

        fake.publish(&key, SshTransportState::Reconnecting { attempt: 1, retry_in_ms: 100 });
        backend.close(session).expect("cerrar");

        fake.publish(&key, SshTransportState::Connected);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(fake.requests().len(), 1, "una pestaña cerrada no debe reabrir su shell");
    }
}

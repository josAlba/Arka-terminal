//! Interactive SSH shell adapter.
//!
//! This is a thin adapter over the application port
//! [`SshConnectionManager`] (ADR 0007): it maps a `SessionId` to the manager's
//! [`SshChannelId`], forwards channel events to the UI and delegates writes,
//! resizes and closes. It owns no runtime and never authenticates by itself.

use std::{
    collections::HashMap,
    sync::{
        mpsc::{self, Receiver, Sender},
        Arc, Mutex, MutexGuard,
    },
};

use arka_application::{
    RemoteAuth, SshAuthKind, SshChannelEvent, SshChannelId, SshChannelRequest, SshConnectionKey,
    SshConnectionManager, SshManagerError, TerminalBackend, TerminalError, TerminalEvent,
    TerminalSpec,
};
use arka_domain::SessionId;

/// Interactive SSH shell adapter built on the shared connection manager.
pub struct SshTerminalBackend {
    manager: Arc<dyn SshConnectionManager>,
    sessions: Mutex<HashMap<SessionId, SshChannelId>>,
}

impl SshTerminalBackend {
    #[must_use]
    pub fn new(manager: Arc<dyn SshConnectionManager>) -> Self {
        Self { manager, sessions: Mutex::new(HashMap::new()) }
    }

    fn lock(&self) -> Result<MutexGuard<'_, HashMap<SessionId, SshChannelId>>, TerminalError> {
        self.sessions.lock().map_err(|_| TerminalError::new("registro de sesiones SSH bloqueado"))
    }

    fn channel(&self, session_id: SessionId) -> Result<SshChannelId, TerminalError> {
        self.lock()?.get(&session_id).copied().ok_or_else(|| TerminalError::not_found(session_id))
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

        let auth_kind = match auth {
            RemoteAuth::Password(_) => SshAuthKind::Password,
            RemoteAuth::PrivateKey { .. } => SshAuthKind::PrivateKey,
            RemoteAuth::Agent => SshAuthKind::Agent,
        };
        let key = SshConnectionKey { host_id, hostname, port, username, auth_kind };

        let (channel, channel_rx) = self
            .manager
            .open_channel(&key, SshChannelRequest::Shell { cols: cols.max(1), rows: rows.max(1) })
            .map_err(|error| TerminalError::new(error.to_string()))?;

        self.lock()?.insert(session_id, channel);

        let (events_tx, events_rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("arka-ssh-events".to_string())
            .spawn(move || forward(channel_rx, events_tx));
        if let Err(error) = spawned {
            self.lock()?.remove(&session_id);
            return Err(TerminalError::new(format!(
                "no se pudo iniciar el hilo de eventos SSH: {error}"
            )));
        }

        Ok(events_rx)
    }

    fn write(&self, session_id: SessionId, data: &[u8]) -> Result<(), TerminalError> {
        let channel = self.channel(session_id)?;
        self.manager
            .write(channel, data)
            .map_err(|error| TerminalError::new(manager_message(error)))
    }

    fn resize(&self, session_id: SessionId, cols: u16, rows: u16) -> Result<(), TerminalError> {
        let channel = self.channel(session_id)?;
        self.manager
            .resize(channel, cols.max(1), rows.max(1))
            .map_err(|error| TerminalError::new(manager_message(error)))
    }

    fn close(&self, session_id: SessionId) -> Result<(), TerminalError> {
        let channel =
            self.lock()?.remove(&session_id).ok_or_else(|| TerminalError::not_found(session_id))?;
        match self.manager.close_channel(channel) {
            // The channel task may already have ended; closing is idempotent.
            Ok(()) | Err(SshManagerError::ChannelClosed(_)) => Ok(()),
            Err(error) => Err(TerminalError::new(error.to_string())),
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

/// Maps manager events to terminal events until the channel ends.
fn forward(channel: Receiver<SshChannelEvent>, events: Sender<TerminalEvent>) {
    for event in channel {
        let mapped = match event {
            SshChannelEvent::Connected => TerminalEvent::Connected,
            SshChannelEvent::Data(data) => TerminalEvent::Data(data),
            SshChannelEvent::ExitStatus(code) => TerminalEvent::Disconnected {
                reason: Some(format!("la sesión SSH terminó con código {code}")),
            },
            SshChannelEvent::Eof => TerminalEvent::Disconnected { reason: None },
            SshChannelEvent::Error(message) => TerminalEvent::Error(message),
        };
        let finished = matches!(&mapped, TerminalEvent::Disconnected { .. });
        if events.send(mapped).is_err() || finished {
            return;
        }
    }

    let _ = events.send(TerminalEvent::Disconnected { reason: None });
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
        channels: HashMap<SshChannelId, Sender<SshChannelEvent>>,
        writes: Vec<(SshChannelId, Vec<u8>)>,
        resizes: Vec<(SshChannelId, u16, u16)>,
        closed: Vec<SshChannelId>,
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

        fn last_channel(&self) -> SshChannelId {
            self.state.lock().unwrap().channels.keys().copied().max().expect("algún canal abierto")
        }

        fn requests(&self) -> Vec<(SshConnectionKey, SshChannelRequest)> {
            self.state.lock().unwrap().requests.clone()
        }

        fn writes(&self) -> Vec<(SshChannelId, Vec<u8>)> {
            self.state.lock().unwrap().writes.clone()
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

        fn transport_state(
            &self,
            _key: &SshConnectionKey,
        ) -> Option<arka_application::SshTransportState> {
            None
        }

        fn subscribe_transport(
            &self,
        ) -> Receiver<(SshConnectionKey, arka_application::SshTransportState)> {
            let (_tx, rx) = mpsc::channel();
            rx
        }
    }

    fn remote_spec(host_id: HostId) -> TerminalSpec {
        TerminalSpec::Remote {
            host_id,
            hostname: "srv.example.com".to_string(),
            port: 2222,
            username: "deploy".to_string(),
            auth: RemoteAuth::Password("secreto".to_string()),
            cols: 100,
            rows: 30,
        }
    }

    fn backend() -> (Arc<FakeManager>, SshTerminalBackend) {
        let fake = Arc::new(FakeManager::default());
        (Arc::clone(&fake), SshTerminalBackend::new(fake))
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
}

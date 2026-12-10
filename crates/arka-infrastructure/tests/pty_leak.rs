//! PTY leak/soak test (ARK-907).
//!
//! Opens and closes many real `/bin/sh` PTYs, sequentially and in small
//! batches, and asserts the backend forgets every session. Each session has a
//! receive timeout and a drop guard so a failure still closes what it opened.

use std::{
    path::Path,
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

use arka_application::{TerminalBackend, TerminalEvent, TerminalSpec};
use arka_domain::SessionId;
use arka_infrastructure::LocalPtyBackend;

const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const SESSIONS: usize = 30;
const BATCH_SIZE: usize = 5;

fn shell_available() -> bool {
    Path::new("/bin/sh").is_file()
}

fn local_spec() -> TerminalSpec {
    TerminalSpec::Local {
        shell: "/bin/sh".into(),
        cwd: std::env::current_dir().ok(),
        cols: 80,
        rows: 24,
    }
}

/// Closes its session on drop, so a panicking assertion never leaves a PTY
/// registered in the backend.
struct SessionGuard<'a> {
    backend: &'a LocalPtyBackend,
    id: Option<SessionId>,
}

impl<'a> SessionGuard<'a> {
    fn open(backend: &'a LocalPtyBackend) -> (Self, Receiver<TerminalEvent>) {
        let id = SessionId::new();
        let events = backend.open(id, local_spec()).expect("no se pudo abrir el PTY local");
        (Self { backend, id: Some(id) }, events)
    }

    fn id(&self) -> SessionId {
        self.id.expect("la sesión sigue viva hasta close()")
    }

    fn close(&mut self) {
        if let Some(id) = self.id.take() {
            self.backend.close(id).expect("no se pudo cerrar el PTY local");
        }
    }
}

impl Drop for SessionGuard<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let _ = self.backend.close(id);
        }
    }
}

fn wait_connected(events: &Receiver<TerminalEvent>, id: SessionId) {
    let deadline = Instant::now() + OPEN_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "timeout esperando Connected de la sesión {id}");
        match events.recv_timeout(remaining) {
            Ok(TerminalEvent::Connected) => return,
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {
                panic!("timeout esperando Connected de la sesión {id}");
            }
            Err(RecvTimeoutError::Disconnected) => {
                panic!("el canal de la sesión {id} se cerró antes de Connected");
            }
        }
    }
}

/// Opens one PTY, asks the shell to exit and closes the backend session.
fn open_exit_close(backend: &LocalPtyBackend) {
    let (mut guard, events) = SessionGuard::open(backend);
    let id = guard.id();
    wait_connected(&events, id);

    backend.write(id, b"exit\n").expect("no se pudo escribir exit en el PTY");
    // Drop the receiver first: the reader thread notices and exits, matching
    // how the UI tears a tab down.
    drop(events);
    guard.close();
}

#[test]
fn local_pty_sessions_do_not_leak_when_opened_sequentially() {
    if !shell_available() {
        eprintln!("se omite: /bin/sh no está disponible");
        return;
    }

    let backend = LocalPtyBackend::new();
    assert_eq!(backend.session_count(), 0, "el backend arranca sin sesiones");

    for _ in 0..SESSIONS {
        open_exit_close(&backend);
    }

    assert_eq!(
        backend.session_count(),
        0,
        "quedaron PTYs registrados tras abrir y cerrar {SESSIONS} sesiones"
    );
}

#[test]
fn local_pty_sessions_do_not_leak_when_opened_in_batches() {
    if !shell_available() {
        eprintln!("se omite: /bin/sh no está disponible");
        return;
    }

    let backend = LocalPtyBackend::new();

    for batch in 0..SESSIONS / BATCH_SIZE {
        let mut guards = Vec::with_capacity(BATCH_SIZE);
        let mut receivers = Vec::with_capacity(BATCH_SIZE);

        for _ in 0..BATCH_SIZE {
            let (guard, events) = SessionGuard::open(&backend);
            wait_connected(&events, guard.id());
            guards.push(guard);
            receivers.push(events);
        }
        assert_eq!(
            backend.session_count(),
            BATCH_SIZE,
            "el lote {batch} no registró las {BATCH_SIZE} sesiones"
        );

        for (guard, events) in guards.iter_mut().zip(receivers) {
            backend
                .write(guard.id(), b"exit\n")
                .expect("no se pudo escribir exit en un PTY del lote");
            drop(events);
        }
        for guard in &mut guards {
            guard.close();
        }
        assert_eq!(backend.session_count(), 0, "el lote {batch} dejó sesiones registradas");
    }
}

#[test]
fn closing_an_unknown_session_is_an_error_not_a_leak() {
    if !shell_available() {
        eprintln!("se omite: /bin/sh no está disponible");
        return;
    }

    let backend = LocalPtyBackend::new();
    let unknown = SessionId::new();
    assert!(backend.close(unknown).is_err());
    assert_eq!(backend.session_count(), 0);
}

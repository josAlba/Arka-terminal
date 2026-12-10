use std::{
    collections::HashMap,
    io::{Read, Write},
    sync::{
        mpsc::{self, Receiver},
        Mutex,
    },
};

use arka_application::{TerminalBackend, TerminalError, TerminalEvent, TerminalSpec};
use arka_domain::SessionId;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

struct LocalSession {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send>,
}

/// Local shell adapter backed by a real PTY (`portable-pty`).
///
/// This is what makes Arka usable as a local terminal, not only as an SSH
/// client: `htop`, `vim`, TUIs and interactive prompts all work.
#[derive(Default)]
pub struct LocalPtyBackend {
    sessions: Mutex<HashMap<SessionId, LocalSession>>,
}

impl LocalPtyBackend {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<SessionId, LocalSession>>, TerminalError> {
        self.sessions.lock().map_err(|_| TerminalError::new("registro de PTYs bloqueado"))
    }

    /// Number of live PTY sessions.
    ///
    /// Hidden from the docs and intended for leak/soak tests (ARK-907); it is
    /// not part of the terminal API the rest of the app consumes.
    #[doc(hidden)]
    #[must_use]
    pub fn session_count(&self) -> usize {
        self.sessions.lock().map_or(0, |sessions| sessions.len())
    }
}

impl TerminalBackend for LocalPtyBackend {
    fn open(
        &self,
        session_id: SessionId,
        spec: TerminalSpec,
    ) -> Result<Receiver<TerminalEvent>, TerminalError> {
        let TerminalSpec::Local { shell, cwd, cols, rows } = spec else {
            return Err(TerminalError::new("LocalPtyBackend solo acepta TerminalSpec::Local"));
        };

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| TerminalError::new(error.to_string()))?;

        let mut command = CommandBuilder::new(&shell);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        if let Some(cwd) = cwd {
            command.cwd(cwd);
        }

        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| TerminalError::new(error.to_string()))?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| TerminalError::new(error.to_string()))?;
        let writer =
            pair.master.take_writer().map_err(|error| TerminalError::new(error.to_string()))?;

        let (events_tx, events_rx) = mpsc::channel();
        let _ = events_tx.send(TerminalEvent::Connected);

        let reader_tx = events_tx.clone();
        std::thread::Builder::new()
            .name(format!("arka-pty-{session_id}"))
            .spawn(move || {
                let mut buffer = [0u8; 8192];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) => {
                            if reader_tx.send(TerminalEvent::Data(buffer[..n].to_vec())).is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            let _ = reader_tx.send(TerminalEvent::Error(error.to_string()));
                            break;
                        }
                    }
                }
                let _ = reader_tx.send(TerminalEvent::Disconnected {
                    reason: Some("el shell local terminó".into()),
                });
            })
            .map_err(|error| TerminalError::new(error.to_string()))?;

        self.lock()?.insert(session_id, LocalSession { master: pair.master, writer, child });

        Ok(events_rx)
    }

    fn write(&self, session_id: SessionId, data: &[u8]) -> Result<(), TerminalError> {
        let mut sessions = self.lock()?;
        let session =
            sessions.get_mut(&session_id).ok_or_else(|| TerminalError::not_found(session_id))?;
        session.writer.write_all(data).map_err(|error| TerminalError::new(error.to_string()))?;
        session.writer.flush().map_err(|error| TerminalError::new(error.to_string()))?;
        Ok(())
    }

    fn resize(&self, session_id: SessionId, cols: u16, rows: u16) -> Result<(), TerminalError> {
        let sessions = self.lock()?;
        let session =
            sessions.get(&session_id).ok_or_else(|| TerminalError::not_found(session_id))?;
        session
            .master
            .resize(PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| TerminalError::new(error.to_string()))?;
        Ok(())
    }

    fn close(&self, session_id: SessionId) -> Result<(), TerminalError> {
        let mut sessions = self.lock()?;
        let mut session =
            sessions.remove(&session_id).ok_or_else(|| TerminalError::not_found(session_id))?;
        let _ = session.child.kill();
        Ok(())
    }
}

impl Drop for LocalPtyBackend {
    fn drop(&mut self) {
        if let Ok(mut sessions) = self.sessions.lock() {
            for (_, mut session) in sessions.drain() {
                let _ = session.child.kill();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn spec() -> TerminalSpec {
        TerminalSpec::Local {
            shell: "/bin/sh".into(),
            cwd: std::env::current_dir().ok(),
            cols: 80,
            rows: 24,
        }
    }

    #[test]
    fn opens_a_shell_and_echoes_output() {
        let backend = LocalPtyBackend::new();
        let session = SessionId::new();
        let events = backend.open(session, spec()).unwrap();

        // The first event is Connected.
        match events.recv_timeout(Duration::from_secs(5)) {
            Ok(TerminalEvent::Connected) => {}
            other => panic!("expected Connected, got {other:?}"),
        }

        backend.write(session, b"echo arka-pty\n").unwrap();
        let mut output = Vec::new();
        while let Ok(event) = events.recv_timeout(Duration::from_secs(5)) {
            if let TerminalEvent::Data(data) = event {
                output.extend_from_slice(&data);
                if String::from_utf8_lossy(&output).contains("arka-pty") {
                    break;
                }
            }
        }
        assert!(
            String::from_utf8_lossy(&output).contains("arka-pty"),
            "no output received: {output:?}"
        );

        backend.close(session).unwrap();
    }

    #[test]
    fn rejects_remote_specs() {
        let backend = LocalPtyBackend::new();
        let result = backend.open(
            SessionId::new(),
            TerminalSpec::Remote {
                host_id: arka_domain::HostId::new(),
                hostname: "example.com".into(),
                port: 22,
                username: "me".into(),
                auth: arka_application::RemoteAuth::Agent,
                cols: 80,
                rows: 24,
            },
        );
        assert!(result.is_err());
    }
}

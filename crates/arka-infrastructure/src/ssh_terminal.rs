use std::{
    collections::HashMap,
    sync::{
        mpsc::{self, Receiver, Sender},
        Mutex,
    },
};

use arka_application::{RemoteAuth, TerminalBackend, TerminalError, TerminalEvent, TerminalSpec};
use arka_domain::SessionId;
use russh::ChannelMsg;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use crate::ssh;

enum SshInput {
    Data(Vec<u8>),
    Resize(u16, u16),
    Close,
}

struct SshSessionControl {
    input: UnboundedSender<SshInput>,
}

/// Interactive SSH shell adapter (PTY + shell channel) built on `russh`.
pub struct SshTerminalBackend {
    runtime: tokio::runtime::Runtime,
    sessions: Mutex<HashMap<SessionId, SshSessionControl>>,
}

impl SshTerminalBackend {
    pub fn new() -> Result<Self, TerminalError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("arka-ssh")
            .build()
            .map_err(|error| TerminalError::new(error.to_string()))?;
        Ok(Self { runtime, sessions: Mutex::new(HashMap::new()) })
    }

    fn lock(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<SessionId, SshSessionControl>>, TerminalError>
    {
        self.sessions.lock().map_err(|_| TerminalError::new("registro de sesiones SSH bloqueado"))
    }
}

impl TerminalBackend for SshTerminalBackend {
    fn open(
        &self,
        session_id: SessionId,
        spec: TerminalSpec,
    ) -> Result<Receiver<TerminalEvent>, TerminalError> {
        let TerminalSpec::Remote { hostname, port, username, auth, cols, rows, .. } = spec else {
            return Err(TerminalError::new("SshTerminalBackend solo acepta TerminalSpec::Remote"));
        };

        let (events_tx, events_rx) = mpsc::channel();
        let (input_tx, input_rx) = unbounded_channel();

        self.runtime.spawn(async move {
            if let Err(error) =
                run_shell(hostname, port, username, auth, cols, rows, events_tx.clone(), input_rx)
                    .await
            {
                let message = error.to_string();
                let _ = events_tx.send(TerminalEvent::Error(message.clone()));
                let _ = events_tx.send(TerminalEvent::Disconnected { reason: Some(message) });
            }
        });

        self.lock()?.insert(session_id, SshSessionControl { input: input_tx });
        Ok(events_rx)
    }

    fn write(&self, session_id: SessionId, data: &[u8]) -> Result<(), TerminalError> {
        let sessions = self.lock()?;
        let session =
            sessions.get(&session_id).ok_or_else(|| TerminalError::not_found(session_id))?;
        session
            .input
            .send(SshInput::Data(data.to_vec()))
            .map_err(|_| TerminalError::new("la sesión SSH ya está cerrada"))
    }

    fn resize(&self, session_id: SessionId, cols: u16, rows: u16) -> Result<(), TerminalError> {
        let sessions = self.lock()?;
        let session =
            sessions.get(&session_id).ok_or_else(|| TerminalError::not_found(session_id))?;
        session
            .input
            .send(SshInput::Resize(cols.max(1), rows.max(1)))
            .map_err(|_| TerminalError::new("la sesión SSH ya está cerrada"))
    }

    fn close(&self, session_id: SessionId) -> Result<(), TerminalError> {
        let mut sessions = self.lock()?;
        let session =
            sessions.remove(&session_id).ok_or_else(|| TerminalError::not_found(session_id))?;
        let _ = session.input.send(SshInput::Close);
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_shell(
    hostname: String,
    port: u16,
    username: String,
    auth: RemoteAuth,
    cols: u16,
    rows: u16,
    events: Sender<TerminalEvent>,
    mut input: UnboundedReceiver<SshInput>,
) -> anyhow::Result<()> {
    let session = ssh::connect(&hostname, port, &username, &auth).await?;
    let mut channel = session.channel_open_session().await?;

    channel
        .request_pty(
            false,
            "xterm-256color",
            u32::from(cols.max(1)),
            u32::from(rows.max(1)),
            0,
            0,
            &[],
        )
        .await?;
    channel.request_shell(true).await?;

    let _ = events.send(TerminalEvent::Connected);

    loop {
        tokio::select! {
            message = channel.wait() => {
                match message {
                    Some(ChannelMsg::Data { data }) => {
                        if events.send(TerminalEvent::Data(data.to_vec())).is_err() {
                            break;
                        }
                    }
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        if events.send(TerminalEvent::Data(data.to_vec())).is_err() {
                            break;
                        }
                    }
                    Some(ChannelMsg::ExitStatus { .. })
                    | Some(ChannelMsg::Eof)
                    | Some(ChannelMsg::Close)
                    | None => break,
                    _ => {}
                }
            }
            incoming = input.recv() => {
                match incoming {
                    Some(SshInput::Data(data)) => {
                        channel.data(&data[..]).await?;
                    }
                    Some(SshInput::Resize(cols, rows)) => {
                        channel
                            .window_change(u32::from(cols), u32::from(rows), 0, 0)
                            .await?;
                    }
                    Some(SshInput::Close) | None => {
                        let _ = channel.eof().await;
                        break;
                    }
                }
            }
        }
    }

    let _ = events.send(TerminalEvent::Disconnected { reason: None });
    let _ = session.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    Ok(())
}

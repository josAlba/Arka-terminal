//! Interactive host-key confirmation (ARK-204P).
//!
//! The SSH transport runs on its own tokio runtime, so it cannot draw an egui
//! modal. Instead it hands a [`HostKeyChallenge`] to a [`HostKeyPrompter`] and
//! blocks on the answer while it is inside `spawn_blocking`. The UI owns the
//! receiving end of [`prompt_channel`] and answers with a [`HostKeyDecision`].
//!
//! When nobody is listening (unit tests, headless runs) the sender is dropped
//! and the prompter answers `Reject`; a configured transport with no prompter
//! keeps the historical TOFU behaviour, as decided by the caller.

use std::{
    sync::{mpsc::Sender, Arc, Mutex},
    time::Duration,
};

/// How an offered server key differs from what `known_hosts` records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyStatus {
    /// The host was never seen before.
    Unknown,
    /// A key is recorded for the host but it is not the offered one.
    Changed,
}

/// What the user must confirm before the handshake continues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyChallenge {
    /// Endpoint the client is connecting to.
    pub host: String,
    /// Port of the endpoint.
    pub port: u16,
    /// SHA-256 fingerprint of the offered key, formatted as `SHA256:<base64>`.
    pub fingerprint: String,
    /// Whether the key is new or replaced a recorded one.
    pub status: HostKeyStatus,
    /// `known_hosts` file the decision would update.
    pub known_hosts_path: String,
}

/// The only two answers a host-key prompt accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyDecision {
    /// Trust the key and learn/replace it in `known_hosts`.
    Accept,
    /// Abort the connection and leave `known_hosts` untouched.
    Reject,
}

/// One pending confirmation: the challenge plus the channel used to answer it.
pub struct HostKeyPromptRequest {
    pub challenge: HostKeyChallenge,
    pub respond: Sender<HostKeyDecision>,
}

/// Blocks the SSH worker until the user (or the timeout) answers.
pub trait HostKeyPrompter: Send + Sync {
    /// Presents `challenge` and waits for a decision.
    fn prompt(&self, challenge: HostKeyChallenge) -> HostKeyDecision;
}

/// Upper bound for a user answer. Past it the connection is rejected instead of
/// holding the handshake forever.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

/// Sends requests to the UI and waits for the matching decision.
struct ChannelPrompter {
    requests: Mutex<Sender<HostKeyPromptRequest>>,
}

impl HostKeyPrompter for ChannelPrompter {
    fn prompt(&self, challenge: HostKeyChallenge) -> HostKeyDecision {
        let (respond, decision) = std::sync::mpsc::channel();
        let sent = match self.requests.lock() {
            Ok(requests) => requests.send(HostKeyPromptRequest { challenge, respond }).is_ok(),
            Err(_poisoned) => false,
        };
        if !sent {
            // No UI listening: fail closed.
            return HostKeyDecision::Reject;
        }
        decision.recv_timeout(PROMPT_TIMEOUT).unwrap_or(HostKeyDecision::Reject)
    }
}

/// Builds the prompter used by the SSH transports plus the receiver the UI
/// drains each frame.
///
/// Dropping the receiver makes every later prompt reject immediately, which is
/// what headless runs and tests rely on.
#[must_use]
pub fn prompt_channel(
) -> (Arc<dyn HostKeyPrompter>, std::sync::mpsc::Receiver<HostKeyPromptRequest>) {
    let (requests, receiver) = std::sync::mpsc::channel();
    (Arc::new(ChannelPrompter { requests: Mutex::new(requests) }), receiver)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn challenge(status: HostKeyStatus) -> HostKeyChallenge {
        HostKeyChallenge {
            host: "example.com".to_string(),
            port: 2222,
            fingerprint: "SHA256:abc".to_string(),
            status,
            known_hosts_path: "/tmp/known_hosts".to_string(),
        }
    }

    #[test]
    fn channel_roundtrip_delivers_the_challenge_and_the_decision() {
        let (prompter, receiver) = prompt_channel();
        let challenge = challenge(HostKeyStatus::Unknown);

        let worker = std::thread::spawn(move || prompter.prompt(challenge));

        let request =
            receiver.recv_timeout(Duration::from_secs(1)).expect("el prompt debe llegar a la UI");
        assert_eq!(request.challenge.host, "example.com");
        assert_eq!(request.challenge.status, HostKeyStatus::Unknown);
        request.respond.send(HostKeyDecision::Accept).expect("la UI responde");

        assert_eq!(worker.join().expect("el hilo del prompt termina"), HostKeyDecision::Accept);
    }

    #[test]
    fn channel_rejects_when_the_ui_says_no() {
        let (prompter, receiver) = prompt_channel();

        let worker = std::thread::spawn(move || prompter.prompt(challenge(HostKeyStatus::Changed)));
        let request = receiver.recv_timeout(Duration::from_secs(1)).expect("el prompt llega");
        request.respond.send(HostKeyDecision::Reject).expect("la UI responde");

        assert_eq!(worker.join().expect("el hilo del prompt termina"), HostKeyDecision::Reject);
    }

    #[test]
    fn dropping_the_ui_receiver_rejects_instead_of_hanging() {
        let (prompter, receiver) = prompt_channel();
        drop(receiver);

        assert_eq!(prompter.prompt(challenge(HostKeyStatus::Unknown)), HostKeyDecision::Reject);
    }

    #[test]
    fn dropping_the_responder_times_out_as_reject() {
        let (prompter, receiver) = prompt_channel();
        let worker = std::thread::spawn(move || prompter.prompt(challenge(HostKeyStatus::Unknown)));
        let request = receiver.recv_timeout(Duration::from_secs(1)).expect("el prompt llega");
        drop(request);
        // The responder was dropped: `recv_timeout` reports disconnection and the
        // prompter stays fail-closed. (The production timeout is 120 s, so this
        // test relies on the disconnected error, not on waiting for it.)
        assert_eq!(worker.join().expect("el hilo del prompt termina"), HostKeyDecision::Reject);
    }
}

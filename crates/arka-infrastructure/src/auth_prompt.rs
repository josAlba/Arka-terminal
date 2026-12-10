//! Interactive authentication prompts (ARK-225).
//!
//! Keyboard-interactive authentication (password + OTP, 2FA, challenge
//! questions) happens inside the SSH transport task, which cannot draw an egui
//! modal. The transport hands a [`AuthPromptRequest`] to an [`AuthPrompter`]
//! and blocks on the answer; the UI owns the receiving end of
//! [`prompt_channel`] and answers through an [`AuthPromptHandle`].
//!
//! Answers travel in [`Zeroizing`] buffers and are never logged. When nobody is
//! listening (headless runs) or the timeout elapses, the transport treats the
//! challenge as cancelled and rejects the authentication instead of holding the
//! handshake forever.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, Sender},
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};

use zeroize::Zeroizing;

/// Upper bound for one user answer. Past it the challenge is treated as
/// cancelled instead of holding the authentication forever.
pub const AUTH_PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

/// One field the server asks the user to fill in.
///
/// `echo` mirrors the server hint: password and OTP fields are not echoed, so
/// the UI must render them masked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthPromptField {
    pub label: String,
    pub echo: bool,
}

/// What the transport knows when it asks for interactive credentials.
///
/// This type never carries answers: it only describes the challenge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthPromptDetails {
    /// Human-readable endpoint, for example `deploy@srv.example.com:2222`.
    pub host_label: String,
    /// Server-provided challenge name (`Keyboard-Interactive` prompts).
    pub name: String,
    /// Server-provided instructions shown above the fields.
    pub instructions: String,
    /// Fields the user must answer, in order.
    pub prompts: Vec<AuthPromptField>,
}

/// One pending challenge handed to the UI, plus the id used to answer it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthPromptRequest {
    pub id: u64,
    pub host_label: String,
    pub name: String,
    pub instructions: String,
    pub prompts: Vec<AuthPromptField>,
}

/// The user's answers, one per prompt in the request.
///
/// The payload is [`Zeroizing`] so it is wiped on drop, and `Debug` is
/// deliberately not derived: it would print the secrets.
pub struct AuthPromptResponse {
    pub answers: Vec<Zeroizing<String>>,
}

impl std::fmt::Debug for AuthPromptResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthPromptResponse")
            .field("answers", &format_args!("[{} ocultas]", self.answers.len()))
            .finish()
    }
}

/// Blocks the SSH worker until the user (or the timeout) answers.
///
/// `None` means the challenge was cancelled, timed out, or no UI is listening;
/// the caller must reject the authentication.
pub trait AuthPrompter: Send + Sync {
    fn prompt(&self, details: AuthPromptDetails) -> Option<AuthPromptResponse>;
}

/// Locks a `std::sync::Mutex` without panicking on poisoning.
///
/// The protected data is plain bookkeeping; recovering is safer than aborting a
/// connection because another thread panicked.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Shared state between the prompter (SSH side) and the handle (UI side).
struct Registry {
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, Sender<AuthPromptResponse>>>,
    requests: Mutex<Sender<AuthPromptRequest>>,
}

/// Sends requests to the UI and waits for the matching answer.
struct ChannelPrompter {
    registry: Arc<Registry>,
    timeout: Duration,
}

impl AuthPrompter for ChannelPrompter {
    fn prompt(&self, details: AuthPromptDetails) -> Option<AuthPromptResponse> {
        let id = self.registry.next_id.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        let (respond, answer) = std::sync::mpsc::channel();
        lock(&self.registry.pending).insert(id, respond);

        let request = AuthPromptRequest {
            id,
            host_label: details.host_label,
            name: details.name,
            instructions: details.instructions,
            prompts: details.prompts,
        };
        let sent = lock(&self.registry.requests).send(request).is_ok();
        if !sent {
            // No UI listening: fail closed and forget the slot.
            lock(&self.registry.pending).remove(&id);
            return None;
        }

        let outcome = answer.recv_timeout(self.timeout).ok();
        lock(&self.registry.pending).remove(&id);
        outcome
    }
}

/// UI-side handle used to answer or cancel pending challenges by id.
#[derive(Clone)]
pub struct AuthPromptHandle {
    registry: Arc<Registry>,
}

impl AuthPromptHandle {
    /// Delivers `answers` to the pending prompt `id`.
    ///
    /// Returns `false` when the id is unknown (already answered, cancelled or
    /// timed out). The slot is removed so an id can never be answered twice.
    pub fn respond(&self, id: u64, answers: Vec<Zeroizing<String>>) -> bool {
        let sender = lock(&self.registry.pending).remove(&id);
        match sender {
            Some(sender) => sender.send(AuthPromptResponse { answers }).is_ok(),
            None => false,
        }
    }

    /// Abandons the pending prompt `id`. The transport sees `None`.
    pub fn cancel(&self, id: u64) -> bool {
        lock(&self.registry.pending).remove(&id).is_some()
    }
}

/// Builds the prompter used by the SSH transports plus the UI handle and the
/// receiver it drains each frame.
///
/// Dropping the receiver makes every later prompt fail closed immediately,
/// which is what headless runs and tests rely on.
#[must_use]
pub fn prompt_channel() -> (Arc<dyn AuthPrompter>, AuthPromptHandle, Receiver<AuthPromptRequest>) {
    prompt_channel_with_timeout(AUTH_PROMPT_TIMEOUT)
}

/// Like [`prompt_channel`] but with an explicit timeout.
///
/// Used by tests that cannot wait two minutes; production uses the default.
#[must_use]
pub fn prompt_channel_with_timeout(
    timeout: Duration,
) -> (Arc<dyn AuthPrompter>, AuthPromptHandle, Receiver<AuthPromptRequest>) {
    let (requests, receiver) = std::sync::mpsc::channel();
    let registry = Arc::new(Registry {
        next_id: AtomicU64::new(0),
        pending: Mutex::new(HashMap::new()),
        requests: Mutex::new(requests),
    });
    let prompter = Arc::new(ChannelPrompter { registry: Arc::clone(&registry), timeout });
    (prompter, AuthPromptHandle { registry }, receiver)
}

#[cfg(test)]
mod tests {
    use std::{thread, time::Duration};

    use super::*;

    fn details() -> AuthPromptDetails {
        details_named("OTP")
    }

    fn details_named(name: &str) -> AuthPromptDetails {
        AuthPromptDetails {
            host_label: "deploy@srv.example.com:2222".to_string(),
            name: name.to_string(),
            instructions: "Introduce el código de tu aplicación".to_string(),
            prompts: vec![
                AuthPromptField { label: "Código:".to_string(), echo: false },
                AuthPromptField { label: "Contraseña:".to_string(), echo: false },
            ],
        }
    }

    #[test]
    fn channel_roundtrip_delivers_the_prompts_and_returns_the_answers() {
        let (prompter, handle, requests) = prompt_channel();

        let worker = thread::spawn(move || prompter.prompt(details()));

        let request =
            requests.recv_timeout(Duration::from_secs(1)).expect("el prompt debe llegar a la UI");
        assert_eq!(request.host_label, "deploy@srv.example.com:2222");
        assert_eq!(request.name, "OTP");
        assert_eq!(request.prompts.len(), 2);
        assert!(!request.prompts[0].echo);
        assert_eq!(request.prompts[1].label, "Contraseña:");

        assert!(handle.respond(
            request.id,
            vec![Zeroizing::new("123456".to_string()), Zeroizing::new("secreto".to_string())],
        ));

        let response = worker.join().expect("el hilo del prompt termina").expect("hay respuesta");
        assert_eq!(response.answers.len(), 2);
        assert_eq!(response.answers[0].as_str(), "123456");
        assert_eq!(response.answers[1].as_str(), "secreto");
    }

    #[test]
    fn respond_to_an_unknown_id_is_rejected() {
        let (_prompter, handle, _requests) = prompt_channel();

        assert!(!handle.respond(9_999, vec![Zeroizing::new("x".to_string())]));
        assert!(!handle.cancel(9_999));
    }

    #[test]
    fn cancel_returns_none_instead_of_waiting_for_the_timeout() {
        let (prompter, handle, requests) = prompt_channel();

        let worker = thread::spawn(move || prompter.prompt(details()));
        let request = requests.recv_timeout(Duration::from_secs(1)).expect("el prompt llega");

        assert!(handle.cancel(request.id), "cancelar un id pendiente debe funcionar");
        assert!(
            worker.join().expect("el hilo del prompt termina").is_none(),
            "cancelar no puede devolver respuestas"
        );
        assert!(!handle.respond(request.id, vec![Zeroizing::new("tarde".to_string())]));
    }

    #[test]
    fn timeout_returns_none_without_an_answer() {
        let (prompter, _handle, requests) = prompt_channel_with_timeout(Duration::from_millis(50));

        let worker = thread::spawn(move || prompter.prompt(details()));
        let request = requests.recv_timeout(Duration::from_secs(1)).expect("el prompt llega");
        // Keep the request (and its id) alive but never answer it.
        assert_eq!(request.id, 1);

        assert!(
            worker.join().expect("el hilo del prompt termina").is_none(),
            "sin respuesta, el prompt debe agotar el tiempo"
        );
    }

    #[test]
    fn concurrent_prompts_do_not_cross_talk() {
        let (prompter, handle, requests) = prompt_channel();
        let first = Arc::clone(&prompter);
        let second = Arc::clone(&prompter);

        // Each worker identifies itself through the challenge name, so the test
        // does not depend on which thread reaches the channel first.
        let worker_a = thread::spawn(move || first.prompt(details_named("A")));
        let worker_b = thread::spawn(move || second.prompt(details_named("B")));

        let first_request = requests.recv_timeout(Duration::from_secs(1)).expect("primer prompt");
        let second_request = requests.recv_timeout(Duration::from_secs(1)).expect("segundo prompt");
        assert_ne!(first_request.id, second_request.id, "cada solicitud debe tener un id propio");

        // Answer each id with the name it carried; a crossed response would hand
        // the wrong answer to a worker and fail the assertions below.
        for request in [&first_request, &second_request] {
            let answer = format!("answer-{}", request.name);
            assert!(handle.respond(request.id, vec![Zeroizing::new(answer)]));
        }

        let answer_a = worker_a.join().expect("worker a").expect("respuesta a");
        let answer_b = worker_b.join().expect("worker b").expect("respuesta b");
        assert_eq!(answer_a.answers[0].as_str(), "answer-A");
        assert_eq!(answer_b.answers[0].as_str(), "answer-B");
    }

    #[test]
    fn dropping_the_ui_receiver_returns_none_instead_of_hanging() {
        let (prompter, _handle, requests) = prompt_channel();
        drop(requests);

        assert!(prompter.prompt(details()).is_none(), "sin UI el prompt debe fallar cerrado");
    }

    #[test]
    fn the_default_timeout_is_two_minutes() {
        assert_eq!(AUTH_PROMPT_TIMEOUT, Duration::from_secs(120));
    }
}

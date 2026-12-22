//! One desktop admission per terminal writer. The listener waits only for
//! preflight. Its accepted IPC answer stays pending until publication or rollback.
use super::{AppState, execution::Version, make_token};
use std::{
    cell::{Cell, OnceCell},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;

pub(super) struct Preflight {
    pub(super) version: Version,
    pub(super) cancel: Arc<AtomicBool>,
}

#[derive(Clone, serde::Serialize)]
pub(super) struct Check<'a> {
    #[serde(flatten)]
    version: Version,
    pub(super) reply: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AskOutcome {
    Admitted,
    Refused,
    TimedOut,
}

type Release = watch::Sender<Option<Version>>;

pub(super) struct Completion(watch::Receiver<Option<Version>>);

impl Completion {
    pub(super) async fn wait(&mut self) -> Option<Version> {
        self.0.changed().await.ok()?;
        *self.0.borrow()
    }
}

struct Pending {
    reply: String,
    deadline: Instant,
    answer: Option<mpsc::Sender<Option<Release>>>,
    completion: Option<Release>,
}

#[derive(Default)]
pub(super) struct Slot(Mutex<Option<Pending>>);

impl Slot {
    /// Only the first vote can admit a writer. IPC may retry after losing
    /// its response. Even a recovery refusal must join an existing approval,
    /// including after the preflight deadline, or it could unlock a live edit.
    pub(super) fn answer(&self, reply: &str, accept: bool) -> Option<Completion> {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let pending = slot.as_mut().filter(|p| p.reply == reply)?;
        if let Some(release) = &pending.completion {
            return Some(Completion(release.subscribe()));
        }
        let answer = pending.answer.take()?;
        if Instant::now() >= pending.deadline {
            return None;
        }
        if !accept {
            let _ = answer.send(None);
            return None;
        }
        let (release, wait) = watch::channel(None);
        answer.send(Some(release.clone())).ok()?;
        pending.completion = Some(release);
        Some(Completion(wait))
    }

    pub(super) fn cancel_pending(&self) {
        if let Some(pending) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            pending.answer.take();
        }
    }
}

/// Lives outside Client::handle, so every return (including unwinding) drops
/// the batch, document writer and history locks before the desktop is released.
pub(super) struct Scope<'a> {
    slot: &'a Slot,
    state: &'a AppState,
    reply: OnceCell<String>,
    release: Cell<Option<Release>>,
}

impl<'a> Scope<'a> {
    pub(super) fn new(slot: &'a Slot, state: &'a AppState) -> Self {
        Self {
            slot,
            state,
            reply: OnceCell::new(),
            release: Cell::new(None),
        }
    }

    #[cfg(test)]
    pub(super) fn ask(
        &self,
        check: Preflight,
        timeout: Duration,
        notify: impl FnOnce(Check<'_>) -> bool,
    ) -> bool {
        self.ask_outcome(check, timeout, notify) == AskOutcome::Admitted
    }

    pub(super) fn ask_outcome(
        &self,
        check: Preflight,
        timeout: Duration,
        notify: impl FnOnce(Check<'_>) -> bool,
    ) -> AskOutcome {
        let Ok(nonce) = make_token() else {
            return AskOutcome::TimedOut;
        };
        let reply = format!("terminal-ready-{nonce}");
        let deadline = Instant::now() + timeout;
        let (answer, vote) = mpsc::channel();
        {
            let Ok(mut slot) = self.slot.0.lock() else {
                return AskOutcome::TimedOut;
            };
            if slot.is_some() || self.reply.set(reply.clone()).is_err() {
                return AskOutcome::TimedOut;
            }
            *slot = Some(Pending {
                reply: reply.clone(),
                deadline,
                answer: Some(answer),
                completion: None,
            });
        }
        // A cancel just before registration found no pending sender to
        // drop. Check the same job's bit after registration, without taking
        // the service lock. Later cancellations can wake the receiver.
        if check.cancel.load(Ordering::Acquire) {
            return AskOutcome::Refused;
        }
        if !notify(Check {
            version: check.version,
            reply: &reply,
        }) {
            return AskOutcome::TimedOut;
        }
        match vote.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Some(release)) => {
                // With no caller left at preflight, fail closed. Once admitted,
                // subscriber loss cannot end the reservation or cancel the writer.
                if release.is_closed() || Instant::now() >= deadline {
                    return AskOutcome::TimedOut;
                }
                self.release.set(Some(release));
                AskOutcome::Admitted
            }
            Ok(None) => AskOutcome::Refused,
            Err(mpsc::RecvTimeoutError::Timeout) => AskOutcome::TimedOut,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if Instant::now() >= deadline {
                    AskOutcome::TimedOut
                } else {
                    AskOutcome::Refused
                }
            }
        }
    }

    /// End the desktop UI hold immediately after the committed document has
    /// been published to the window, before slower archive or receipt fsyncs.
    /// Calling this early is idempotent with [`Drop`].
    pub(super) fn release_now(&self) {
        let Some(reply) = self.reply.get() else {
            return;
        };
        let released = self.release.take().map(|send| {
            let version = Version::of(&self.state.lock_inner());
            (send, version)
        });
        {
            let mut slot = self.slot.0.lock().unwrap_or_else(|e| e.into_inner());
            if slot.as_ref().is_some_and(|p| &p.reply == reply) {
                *slot = None;
            }
        }
        if let Some((send, version)) = released {
            // Remove the slot before sending. Every subscriber therefore
            // observes the change, even when it first polls after release.
            let _ = send.send(Some(version));
        }
    }
}

impl Drop for Scope<'_> {
    fn drop(&mut self) {
        self.release_now();
    }
}

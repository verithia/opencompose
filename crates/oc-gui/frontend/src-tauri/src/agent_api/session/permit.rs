//! One desktop admission per terminal writer. The listener waits only for
//! preflight. Its accepted IPC answer stays pending until publication or rollback.
use super::{AppState, execution::Version, make_token};
use std::{
    cell::{Cell, OnceCell},
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

#[derive(Clone, serde::Serialize)]
pub(super) struct Check<'a> {
    #[serde(flatten)]
    version: Version,
    pub(super) reply: &'a str,
}

struct Pending {
    reply: String,
    deadline: Instant,
    answer: Option<mpsc::Sender<oneshot::Sender<Version>>>,
}

#[derive(Default)]
pub(super) struct Slot(Mutex<Option<Pending>>);

impl Slot {
    /// A refusal drops the only sender, waking the listener immediately.
    /// A matching answer consumes its right to reply before the async wait.
    pub(super) fn answer(&self, reply: &str, accept: bool) -> Option<oneshot::Receiver<Version>> {
        let mut slot = self.0.lock().ok()?;
        let pending = slot.as_mut().filter(|p| p.reply == reply)?;
        let answer = pending.answer.take()?;
        if !accept || Instant::now() >= pending.deadline {
            return None;
        }
        let (release, wait) = oneshot::channel();
        answer.send(release).ok()?;
        Some(wait)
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
    release: Cell<Option<oneshot::Sender<Version>>>,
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

    pub(super) fn ask(
        &self,
        version: Version,
        timeout: Duration,
        notify: impl FnOnce(Check<'_>) -> bool,
    ) -> bool {
        let Ok(nonce) = make_token() else {
            return false;
        };
        let reply = format!("terminal-ready-{nonce}");
        let deadline = Instant::now() + timeout;
        let (answer, vote) = mpsc::channel();
        {
            let Ok(mut slot) = self.slot.0.lock() else {
                return false;
            };
            if slot.is_some() || self.reply.set(reply.clone()).is_err() {
                return false;
            }
            *slot = Some(Pending {
                reply: reply.clone(),
                deadline,
                answer: Some(answer),
            });
        }
        if !notify(Check {
            version,
            reply: &reply,
        }) {
            return false;
        }
        let Ok(release) = vote.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        else {
            return false;
        };
        if release.is_closed() || Instant::now() >= deadline {
            return false;
        }
        self.release.set(Some(release));
        true
    }
}

impl Drop for Scope<'_> {
    fn drop(&mut self) {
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
            let _ = send.send(version);
        }
    }
}
